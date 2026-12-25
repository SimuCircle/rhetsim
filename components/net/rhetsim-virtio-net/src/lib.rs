//! virtio-net device backend.
//!
//! The device exposes a MAC address, a TX queue and an RX queue. Packets are
//! exchanged with a pluggable [`NetBackend`]:
//!
//! - `null` drops transmitted frames and never produces received ones;
//! - `loopback` feeds transmitted frames back into the RX queue;
//! - `socket-connect:HOST:PORT` / `socket-listen:HOST:PORT` exchange raw
//!   Ethernet frames over TCP, each framed by a 32-bit big-endian length;
//! - `tap[:NAME]` exchanges frames through a Linux TAP device (requires
//!   CAP_NET_ADMIN);
//! - `user` (or `slirp`) is a SLIRP-style user-mode network: DHCP, ARP,
//!   DNS proxy and TCP NAT behind 10.0.2.2/10.0.2.3, with 10.0.2.2 forwarded
//!   to the host loopback.
//!
//! The RX queue is only consumed when a frame is available, so guest buffers
//! stay queued otherwise. Socket/TAP readers call an [`RxKicker`] so a vCPU
//! thread can process the queue and inject the MSI-X interrupt.

pub mod system_desc;

use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::Clock;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
pub use rhetsim_virtio_api::NetBackendKind;
use rhetsim_virtio_api::{
    BackendStats, VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1, VIRTIO_MMIO_SIZE, VIRTIO_NET_F_MAC,
};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Error as IoError, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const VIRTQ_DESC_F_WRITE: u16 = 2;
// VIRTIO_F_VERSION_1 always uses the 12-byte mergeable header, even when
// VIRTIO_NET_F_MRG_RXBUF is not negotiated (Linux does the same).
pub const VIRTIO_NET_HDR_LEN: usize = 12;
const MAX_FRAME_LEN: usize = 65535;
const MAX_TX_PACKET_LEN: usize = MAX_FRAME_LEN + VIRTIO_NET_HDR_LEN;
/// Bound for every host-side RX frame queue (loopback, socket, TAP).
pub const MAX_RX_QUEUE: usize = 1024;
const SOCKET_SLEEP: Duration = Duration::from_millis(20);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_millis(100);
/// Bound on guest-transmitted frames queued for the socket writer thread.
pub const MAX_SOCKET_TX_QUEUE: usize = 64;

pub use rhetsim_virtio_api::{NullKicker, RxKicker};

pub mod user;
pub use user::UserBackend;

pub mod timing;
pub use timing::NetTiming;

/// Packet backend for the virtio-net device.
pub trait NetBackend: Send {
    /// Send one Ethernet frame to the backend.
    fn transmit(&mut self, frame: &[u8]);
    /// Fetch one Ethernet frame to deliver to the guest, if any.
    fn receive(&mut self) -> Option<Vec<u8>>;
}

/// Build the concrete packet backend for a [`NetBackendKind`].
pub trait NetBackendBuild {
    fn build(self, kicker: Arc<dyn RxKicker>) -> RhetResult<Box<dyn NetBackend>>;
}

/// Build the backend, binding slirp user networking to `clock`.
pub fn build_net_backend_with_clock(
    kind: NetBackendKind,
    kicker: Arc<dyn RxKicker>,
    clock: Clock,
) -> RhetResult<Box<dyn NetBackend>> {
    match kind {
        NetBackendKind::Null => Ok(Box::new(NullBackend)),
        NetBackendKind::Loopback => Ok(Box::new(LoopbackBackend::default())),
        NetBackendKind::SocketConnect(address) => {
            Ok(Box::new(SocketBackend::connect(&address, kicker)?))
        }
        NetBackendKind::SocketListen(address) => {
            Ok(Box::new(SocketBackend::listen(&address, kicker)?))
        }
        NetBackendKind::Tap(name) => Ok(Box::new(TapBackend::new(name.as_deref(), kicker)?)),
        NetBackendKind::User => Ok(Box::new(UserBackend::with_clock(kicker, clock)?)),
    }
}

impl NetBackendBuild for NetBackendKind {
    fn build(self, kicker: Arc<dyn RxKicker>) -> RhetResult<Box<dyn NetBackend>> {
        build_net_backend_with_clock(self, kicker, Clock::manual())
    }
}

fn create_net_backend(
    mac: [u8; 6],
    kind: &NetBackendKind,
    kicker: Arc<dyn RxKicker>,
) -> RhetResult<Box<dyn VirtioBackend>> {
    Ok(Box::new(VirtioNet::with_kind(mac, kind.clone(), kicker)?))
}

static NET_OPS: rhetsim_virtio_api::VirtioNetOps = rhetsim_virtio_api::VirtioNetOps {
    create_backend: create_net_backend,
};

fn net_ops() -> &'static rhetsim_virtio_api::VirtioNetOps {
    &NET_OPS
}

rhetsim_virtio_api::register_virtio_net_provider!(net_ops, VIRTIO_NET_PROVIDER_REGISTRATION);

/// Drops transmitted frames and never produces received ones.
pub struct NullBackend;

impl NetBackend for NullBackend {
    fn transmit(&mut self, _frame: &[u8]) {}
    fn receive(&mut self) -> Option<Vec<u8>> {
        None
    }
}

/// A single-port hub: every transmitted frame becomes an RX packet.
#[derive(Default)]
pub struct LoopbackBackend {
    frames: VecDeque<Vec<u8>>,
}

impl NetBackend for LoopbackBackend {
    fn transmit(&mut self, frame: &[u8]) {
        if frame.len() <= MAX_FRAME_LEN && self.frames.len() < MAX_RX_QUEUE {
            self.frames.push_back(frame.to_vec());
        }
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        self.frames.pop_front()
    }
}

type FrameQueue = Arc<Mutex<VecDeque<Vec<u8>>>>;
type SharedWriter = Arc<Mutex<Option<TcpStream>>>;

struct SocketBackend {
    frames: FrameQueue,
    writer: SharedWriter,
    running: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    tx: Option<SyncSender<Vec<u8>>>,
    writer_thread: Option<JoinHandle<()>>,
}

fn socket_writer_loop(frames: Receiver<Vec<u8>>, writer: SharedWriter, running: Arc<AtomicBool>) {
    while running.load(Ordering::Relaxed) {
        match frames.recv_timeout(SOCKET_SLEEP) {
            Ok(frame) => {
                let stream = {
                    let guard = writer.lock_or_recover();
                    guard.as_ref().and_then(|stream| stream.try_clone().ok())
                };
                let Some(mut stream) = stream else {
                    continue;
                };
                let mut packet = Vec::with_capacity(4 + frame.len());
                packet.extend_from_slice(&(frame.len() as u32).to_be_bytes());
                packet.extend_from_slice(&frame);
                tracing::debug!(
                    target: "rhetsim::virtio::net",
                    bytes = frame.len(),
                    "virtio-net socket TX"
                );
                if stream.write_all(&packet).is_err() {
                    let mut guard = writer.lock_or_recover();
                    *guard = None;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

impl SocketBackend {
    fn connect(address: &str, kicker: Arc<dyn RxKicker>) -> RhetResult<Self> {
        let stream = TcpStream::connect(address).map_err(|error| {
            RhetError::Internal(format!("virtio-net socket-connect '{address}': {error}"))
        })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT));
        let reader_stream = stream.try_clone().map_err(|error| {
            RhetError::Internal(format!("virtio-net socket-connect '{address}': {error}"))
        })?;
        let frames: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Some(stream)));
        let running = Arc::new(AtomicBool::new(true));
        let thread_frames = Arc::clone(&frames);
        let thread_running = Arc::clone(&running);
        let thread_writer = Arc::clone(&writer);
        let writer_running = Arc::clone(&running);
        let writer_state = Arc::clone(&writer);
        let (tx, rx) = mpsc::sync_channel(MAX_SOCKET_TX_QUEUE);
        let writer_thread =
            thread::spawn(move || socket_writer_loop(rx, writer_state, writer_running));
        let reader = thread::spawn(move || {
            let mut stream = reader_stream;
            while thread_running.load(Ordering::Relaxed) {
                match read_frame(&mut stream) {
                    Ok(Some(frame)) => {
                        push_frame(&thread_frames, frame);
                        kicker.kick();
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            {
                let mut writer = thread_writer.lock_or_recover();
                *writer = None;
            }
        });
        Ok(Self {
            frames,
            writer,
            running,
            reader: Some(reader),
            tx: Some(tx),
            writer_thread: Some(writer_thread),
        })
    }

    fn listen(address: &str, kicker: Arc<dyn RxKicker>) -> RhetResult<Self> {
        let listener = TcpListener::bind(address).map_err(|error| {
            RhetError::Internal(format!("virtio-net socket-listen '{address}': {error}"))
        })?;
        listener.set_nonblocking(true).map_err(|error| {
            RhetError::Internal(format!("virtio-net socket-listen '{address}': {error}"))
        })?;
        let frames: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));
        let thread_frames = Arc::clone(&frames);
        let thread_running = Arc::clone(&running);
        let thread_writer = Arc::clone(&writer);
        let writer_running = Arc::clone(&running);
        let writer_state = Arc::clone(&writer);
        let (tx, rx) = mpsc::sync_channel(MAX_SOCKET_TX_QUEUE);
        let writer_thread =
            thread::spawn(move || socket_writer_loop(rx, writer_state, writer_running));
        let reader = thread::spawn(move || {
            while thread_running.load(Ordering::Relaxed) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(SOCKET_SLEEP);
                        continue;
                    }
                    Err(_) => {
                        thread::sleep(SOCKET_SLEEP);
                        continue;
                    }
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT));
                tracing::debug!(
                    target: "rhetsim::virtio::net",
                    "virtio-net socket listener accepted connection"
                );
                let Ok(mut reader_stream) = stream.try_clone() else {
                    continue;
                };
                {
                    let mut writer = thread_writer.lock_or_recover();
                    *writer = Some(stream);
                }
                while thread_running.load(Ordering::Relaxed) {
                    match read_frame(&mut reader_stream) {
                        Ok(Some(frame)) => {
                            tracing::debug!(
                                target: "rhetsim::virtio::net",
                                bytes = frame.len(),
                                "virtio-net socket RX"
                            );
                            push_frame(&thread_frames, frame);
                            kicker.kick();
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
                {
                    let mut writer = thread_writer.lock_or_recover();
                    *writer = None;
                }
            }
        });
        Ok(Self {
            frames,
            writer,
            running,
            reader: Some(reader),
            tx: Some(tx),
            writer_thread: Some(writer_thread),
        })
    }
}

impl NetBackend for SocketBackend {
    fn transmit(&mut self, frame: &[u8]) {
        if frame.len() <= MAX_FRAME_LEN {
            if let Some(tx) = &self.tx {
                // Drop when the bounded writer queue is full so the MMIO path
                // never blocks on a stalled socket peer.
                let _ = tx.try_send(frame.to_vec());
            }
        }
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        self.frames.lock_or_recover().pop_front()
    }
}

impl Drop for SocketBackend {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.tx.take();
        {
            let mut writer = self.writer.lock_or_recover();
            if let Some(stream) = writer.take() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(writer_thread) = self.writer_thread.take() {
            let _ = writer_thread.join();
        }
    }
}

struct TapBackend {
    file: Arc<File>,
    frames: FrameQueue,
    running: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl TapBackend {
    fn new(name: Option<&str>, kicker: Arc<dyn RxKicker>) -> RhetResult<Self> {
        let name = name.unwrap_or("rhet0");
        if name.is_empty() || name.len() >= libc::IFNAMSIZ {
            return Err(RhetError::InvalidConfig(format!(
                "invalid TAP interface name '{name}'"
            )));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/net/tun")
            .map_err(|error| {
                RhetError::Internal(format!("open /dev/net/tun for TAP '{name}': {error}"))
            })?;
        // SAFETY: `ifr` is zero-initialized and the name is copied into the
        // fixed-size field below.
        let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
        for (slot, byte) in ifr.ifr_name.iter_mut().zip(name.bytes()) {
            *slot = byte as libc::c_char;
        }
        ifr.ifr_ifru.ifru_flags = (libc::IFF_TAP | libc::IFF_NO_PI) as libc::c_short;
        // SAFETY: the fd is valid and the ioctl initializes `ifr`.
        let result = unsafe { libc::ioctl(file.as_raw_fd(), libc::TUNSETIFF, &mut ifr) };
        if result < 0 {
            return Err(RhetError::PermissionDenied(format!(
                "TAP '{name}' requires CAP_NET_ADMIN: {}",
                std::io::Error::last_os_error()
            )));
        }
        let file = Arc::new(file);
        let fd = file.as_raw_fd();
        let frames: FrameQueue = Arc::new(Mutex::new(VecDeque::new()));
        let running = Arc::new(AtomicBool::new(true));
        let thread_frames = Arc::clone(&frames);
        let thread_running = Arc::clone(&running);
        let thread_file = Arc::clone(&file);
        let reader = thread::spawn(move || {
            let _keepalive = thread_file;
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let mut buffer = [0u8; MAX_FRAME_LEN];
            while thread_running.load(Ordering::Relaxed) {
                // SAFETY: pollfd points at one valid descriptor; the 200 ms
                // timeout lets the thread observe shutdown.
                let ready = unsafe { libc::poll(&mut pollfd, 1, 200) };
                if ready <= 0 {
                    continue;
                }
                if pollfd.revents & libc::POLLIN == 0 {
                    continue;
                }
                // SAFETY: the buffer is writable for its full length and the
                // fd is a TAP descriptor owned by this thread.
                let count = unsafe {
                    libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len())
                };
                if count > 0 {
                    push_frame(&thread_frames, buffer[..count as usize].to_vec());
                    kicker.kick();
                }
            }
        });
        Ok(Self {
            file,
            frames,
            running,
            reader: Some(reader),
        })
    }

    fn transmit_frame(&self, frame: &[u8]) -> std::io::Result<()> {
        let mut file = &*self.file;
        file.write_all(frame)
    }
}

impl NetBackend for TapBackend {
    fn transmit(&mut self, frame: &[u8]) {
        if frame.len() <= MAX_FRAME_LEN {
            let _ = self.transmit_frame(frame);
        }
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        self.frames.lock_or_recover().pop_front()
    }
}

impl Drop for TapBackend {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

pub fn read_frame(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut length = [0u8; 4];
    match stream.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME_LEN {
        return Err(IoError::new(ErrorKind::InvalidData, "invalid frame length"));
    }
    let mut frame = vec![0u8; length];
    stream.read_exact(&mut frame)?;
    Ok(Some(frame))
}

fn push_frame(frames: &FrameQueue, frame: Vec<u8>) {
    if frame.len() > MAX_FRAME_LEN {
        return;
    }
    {
        let mut frames = frames.lock_or_recover();
        if frames.len() >= MAX_RX_QUEUE {
            return;
        }
        frames.push_back(frame);
    }
}

pub struct VirtioNet {
    mac: [u8; 6],
    backend: Box<dyn NetBackend>,
    stats: BackendStats,
    /// Received frame held back because the guest RX buffer was too small.
    pending_rx: Option<Vec<u8>>,
}

impl VirtioNet {
    /// Create a NIC whose backend drops all traffic.
    pub fn new(mac: [u8; 6]) -> Self {
        Self {
            mac,
            backend: Box::new(NullBackend),
            stats: BackendStats::default(),
            pending_rx: None,
        }
    }

    pub fn with_kind(
        mac: [u8; 6],
        kind: NetBackendKind,
        kicker: Arc<dyn RxKicker>,
    ) -> RhetResult<Self> {
        Self::with_kind_and_clock(mac, kind, kicker, Clock::manual())
    }

    /// Create a backend whose slirp user networking uses `clock`.
    pub fn with_kind_and_clock(
        mac: [u8; 6],
        kind: NetBackendKind,
        kicker: Arc<dyn RxKicker>,
        clock: Clock,
    ) -> RhetResult<Self> {
        Ok(Self {
            mac,
            backend: build_net_backend_with_clock(kind, kicker, clock)?,
            stats: BackendStats::default(),
            pending_rx: None,
        })
    }

    pub fn with_backend(mac: [u8; 6], backend: Box<dyn NetBackend>) -> Self {
        Self {
            mac,
            backend,
            stats: BackendStats::default(),
            pending_rx: None,
        }
    }

    /// Data-plane counters since the last device reset.
    pub fn stats(&self) -> BackendStats {
        self.stats
    }

    fn transmit_packet(
        &mut self,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<usize>> {
        let mut packet = Vec::new();
        for desc in chain {
            if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                continue;
            }
            let len = usize::try_from(desc.len).map_err(|_| {
                RhetError::InvalidState("virtio-net TX descriptor length overflow".into())
            })?;
            if len > MAX_TX_PACKET_LEN {
                return Err(RhetError::InvalidState(
                    "virtio-net TX descriptor exceeds the maximum packet length".into(),
                ));
            }
            let Some(total) = packet.len().checked_add(len) else {
                return Err(RhetError::InvalidState(
                    "virtio-net TX packet length overflow".into(),
                ));
            };
            if total > MAX_TX_PACKET_LEN {
                return Err(RhetError::InvalidState(
                    "virtio-net TX packet exceeds the maximum packet length".into(),
                ));
            }
            let bytes = mem.read_guest(desc.addr, len)?;
            packet.extend_from_slice(&bytes);
        }
        tracing::debug!(
            target: "rhetsim::virtio::net",
            bytes = packet.len(),
            header = ?&packet[..packet.len().min(16)],
            "virtio-net TX"
        );
        if packet.len() > VIRTIO_NET_HDR_LEN && packet[1] == 0 {
            let frame = &packet[VIRTIO_NET_HDR_LEN..];
            self.backend.transmit(frame);
            return Ok(Some(frame.len()));
        }
        Ok(None)
    }

    fn receive_packet(
        &mut self,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        let Some(frame) = self.pending_rx.take().or_else(|| self.backend.receive()) else {
            return Ok(None);
        };
        tracing::debug!(
            target: "rhetsim::virtio::net",
            bytes = frame.len(),
            "virtio-net RX"
        );
        let capacity: usize = chain
            .iter()
            .filter(|desc| desc.flags & VIRTQ_DESC_F_WRITE != 0)
            .fold(0usize, |total, desc| {
                total.saturating_add(desc.len as usize)
            });
        let total = VIRTIO_NET_HDR_LEN.saturating_add(frame.len());
        if capacity < total {
            // Keep the frame queued in the device and complete this chain
            // with used_len = 0 so the available ring advances; a later chain
            // with enough capacity delivers the pending frame.
            self.pending_rx = Some(frame);
            return Ok(Some(0));
        }
        let mut packet = vec![0u8; VIRTIO_NET_HDR_LEN];
        packet.extend_from_slice(&frame);
        let mut written = 0usize;
        for desc in chain {
            if desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                continue;
            }
            let count = (desc.len as usize).min(packet.len() - written);
            mem.write_guest(desc.addr, &packet[written..written + count])?;
            written += count;
            if written == packet.len() {
                break;
            }
        }
        Ok(Some(written as u32))
    }
}

impl VirtioBackend for VirtioNet {
    fn device_type(&self) -> u16 {
        1
    }

    fn class_code(&self) -> u32 {
        0x0002_0000
    }

    fn features(&self) -> u64 {
        VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC
    }

    fn num_queues(&self) -> u16 {
        2
    }

    fn config_read(&self, offset: u64) -> u8 {
        match offset {
            0..=5 => self.mac[offset as usize],
            6..=7 => u16::to_le_bytes(1)[offset as usize - 6], // link up
            8..=9 => u16::to_le_bytes(1)[offset as usize - 8], // one queue pair
            _ => 0,
        }
    }

    fn rx_queue(&self) -> Option<u16> {
        Some(0)
    }

    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        match queue {
            0 => {
                let written = self.receive_packet(chain, mem)?;
                if let Some(written) = written {
                    if written > 0 {
                        self.stats.frames_rx += 1;
                        self.stats.bytes_rx +=
                            u64::from(written.saturating_sub(VIRTIO_NET_HDR_LEN as u32));
                    }
                }
                Ok(written)
            }
            1 => {
                if let Some(bytes) = self.transmit_packet(chain, mem)? {
                    self.stats.frames_tx += 1;
                    self.stats.bytes_tx += bytes as u64;
                }
                Ok(Some(0))
            }
            _ => Ok(Some(0)),
        }
    }

    fn reset(&mut self) {
        self.stats = BackendStats::default();
        self.pending_rx = None;
    }

    fn stats(&self) -> Option<BackendStats> {
        Some(self.stats)
    }
}

/// Typed manifest configuration for the virtio-net over MMIO component.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_net_config")]
pub struct VirtioNetConfig {
    /// Network backend (null, loopback, user/slirp, socket-*, tap).
    #[serde(default = "default_virtio_net_backend")]
    pub backend: String,
    /// Optional MAC address in `xx:xx:xx:xx:xx:xx` form.
    #[serde(default)]
    pub mac: Option<String>,
}

fn default_virtio_net_backend() -> String {
    "user".to_string()
}

fn validate_virtio_net_config(config: &VirtioNetConfig) -> Result<(), String> {
    if NetBackendKind::parse(&config.backend).is_none() {
        return Err(format!(
            "unknown virtio-net backend '{}' (expected null, loopback, user/slirp, \
             socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])",
            config.backend
        ));
    }
    if let Some(mac) = &config.mac {
        parse_mac(mac)?;
    }
    Ok(())
}

fn parse_mac(text: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 6 {
        return Err(format!("invalid MAC address '{text}'"));
    }
    let mut mac = [0u8; 6];
    for (index, part) in parts.iter().enumerate() {
        mac[index] =
            u8::from_str_radix(part, 16).map_err(|_| format!("invalid MAC address '{text}'"))?;
    }
    Ok(mac)
}

/// Component class metadata and factory for virtio-net over virtio-mmio.
pub fn virtio_net_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-virtio-net", ComponentCategory::Net)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new()
                .with_system_description(rhetsim_kit::system_desc::SystemDescriptionBehavior {
                    formats: system_desc::behavior_formats(),
                    interrupt_spec: None,
                })
                .with_attach(rhetsim_kit::behavior::AttachRole::NetMmio),
        )
        .unit_caps_from(rhetsim_virtio_api::mmio_unit_declared_caps)
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::IrqSource,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(system_desc::describer)
        .config::<VirtioNetConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioNetConfig>()?;
            let kind = NetBackendKind::parse(&config.backend).ok_or_else(|| {
                RhetError::InvalidConfig(format!("unknown virtio-net backend '{}'", config.backend))
            })?;
            let mac = match config.mac.as_deref() {
                Some(text) => parse_mac(text).map_err(RhetError::InvalidConfig)?,
                None => [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
            };
            let net = VirtioNet::with_kind_and_clock(mac, kind, Arc::new(NullKicker), ctx.clock())?;
            rhetsim_virtio_api::mmio_unit(
                ctx.id.as_str(),
                "rhetsim-io-virtio-net",
                0,
                VIRTIO_MMIO_SIZE,
                Box::new(net),
            )
        })
        .build()
}

rhetsim_kit::register_component!(virtio_net_class, VIRTIO_NET_CLASS_REGISTRATION);

/// Typed manifest configuration for a virtio-net PCI function.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_net_pci_config")]
pub struct VirtioNetPciConfig {
    /// PCI host bridge unit id.
    #[serde(default = "default_pci_bridge_host")]
    pub host: String,
    /// Network backend.
    #[serde(default = "default_virtio_net_backend")]
    pub backend: String,
    /// Optional MAC address.
    #[serde(default)]
    pub mac: Option<String>,
    /// Optional virtio-iommu unit id for DMA translation.
    #[serde(default)]
    pub iommu: Option<String>,
    /// Optional IrqDomain boundary id for MSI/MSI-X routing.
    #[serde(default)]
    pub irq_domain: Option<String>,
    /// Stream id used with `irq_domain` routes (defaults to 0).
    #[serde(default)]
    pub stream_id: Option<u32>,
}

fn default_pci_bridge_host() -> String {
    "pci0".to_string()
}

fn validate_virtio_net_pci_config(config: &VirtioNetPciConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("virtio-net PCI requires a non-empty host".to_string());
    }
    if config.iommu.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-net PCI iommu must not be empty".to_string());
    }
    if config.irq_domain.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-net PCI irq_domain must not be empty".to_string());
    }
    validate_virtio_net_config(&VirtioNetConfig {
        backend: config.backend.clone(),
        mac: config.mac.clone(),
    })
}

/// Component class metadata and factory for a virtio-net PCI function.
pub fn virtio_net_pci_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-virtio-net-pci", ComponentCategory::Net)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new()
                .with_attach(rhetsim_kit::behavior::AttachRole::NetPci),
        )
        .unit_caps_from(rhetsim_virtio_api::pci_unit_declared_caps)
        .roles(&[ComponentRole::MmioDevice])
        .config::<VirtioNetPciConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioNetPciConfig>()?;
            let mac = match config.mac.as_deref() {
                Some(text) => parse_mac(text).map_err(RhetError::InvalidConfig)?,
                None => [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
            };
            let backend = config.backend.clone();
            let clock = ctx.clock();
            rhetsim_virtio_api::pci_unit_lazy(
                ctx.id.as_str(),
                "rhetsim-io-virtio-net-pci",
                config.host,
                Box::new(move |kicker| {
                    let kind = NetBackendKind::parse(&backend).ok_or_else(|| {
                        RhetError::InvalidConfig(format!("unknown virtio-net backend '{backend}'"))
                    })?;
                    Ok(Box::new(VirtioNet::with_kind_and_clock(
                        mac,
                        kind,
                        kicker,
                        clock.clone(),
                    )?) as Box<dyn VirtioBackend>)
                }),
                rhetsim_virtio_api::VirtioPciBindings {
                    iommu: config.iommu,
                    irq_domain: config.irq_domain,
                    stream_id: config.stream_id,
                },
            )
        })
        .build()
}

rhetsim_kit::register_component!(virtio_net_pci_class, VIRTIO_NET_PCI_CLASS_REGISTRATION);
