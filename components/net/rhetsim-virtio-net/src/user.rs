//! User-mode networking backed by libslirp.
//!
//! The guest sees an isolated 10.0.2.0/24 network, following QEMU's
//! user-mode conventions: DHCP leases 10.0.2.15, the gateway and host alias
//! is 10.0.2.2, and DNS queries to 10.0.2.3 are proxied to the host resolver.
//! TCP connections to 10.0.2.2 reach the host's 127.0.0.1; other destinations
//! are NATed by libslirp.
//!
//! libslirp is not thread safe, so a dedicated worker thread owns the
//! `Slirp` instance. Guest frames arrive over a channel, which the worker
//! feeds to `slirp_input`; the worker also runs libslirp's poll loop and
//! delivers frames from `send_packet` to the virtio-net RX queue. A pipe
//! wakes the poll loop when the guest transmits or the backend is dropped.

use super::{NetBackend, RxKicker};
use libslirp_sys as slirp;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::Clock;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use super::MAX_RX_QUEUE;

const MAX_FRAME_LEN: usize = 65535;
/// Bound on guest-transmitted frames queued for the slirp worker.
pub const MAX_USER_TX_QUEUE: usize = 256;
const WAKE_BYTE: u8 = 1;

const VNETWORK: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 0);
const VNETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
pub const VHOST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const VDHCP_START: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const VNAMESERVER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);

/// Owned write end of the libslirp worker wake pipe.
struct WakeWrite {
    fd: OwnedFd,
}

impl WakeWrite {
    fn wake(&self) {
        wake(self.fd.as_raw_fd());
    }
}

/// User-mode (SLIRP) packet backend.
pub struct UserBackend {
    frames: SyncSender<Vec<u8>>,
    rx: Arc<Mutex<VecDeque<Vec<u8>>>>,
    running: Arc<AtomicBool>,
    wake: Arc<WakeWrite>,
    clock: Clock,
    wake_subscription: u64,
    worker: Option<JoinHandle<()>>,
}

impl UserBackend {
    /// Create a backend with a private manual clock (tests/legacy callers).
    pub fn new(kicker: Arc<dyn RxKicker>) -> RhetResult<Self> {
        Self::with_clock(kicker, Clock::manual())
    }

    /// Create a backend driven by the platform simulation clock.
    ///
    /// libslirp's `clock_get_ns` and timer expiry use `clock`; advancing the
    /// clock wakes the worker through a pipe so deterministic timers fire on
    /// simulation time instead of host wall time.
    pub fn with_clock(kicker: Arc<dyn RxKicker>, clock: Clock) -> RhetResult<Self> {
        let mut pipe = [0 as RawFd; 2];
        // SAFETY: `pipe` points at two writable descriptors.
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(RhetError::Internal(format!(
                "user-net wake pipe: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: pipe2 returned two fresh descriptors owned by us.
        let wake_read = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        // SAFETY: same as above for the write end.
        let wake_write = Arc::new(WakeWrite {
            fd: unsafe { OwnedFd::from_raw_fd(pipe[1]) },
        });
        let rx = Arc::new(Mutex::new(VecDeque::new()));
        let callbacks = Box::new(Callbacks {
            rx: Arc::clone(&rx),
            kicker,
            timers: Mutex::new(Vec::new()),
            clock: clock.clone(),
        });
        let callback_table = Box::new(callback_table());
        let config = config();
        // SAFETY: the config, callback table and callback context stay alive
        // for the whole libslirp lifetime; the boxes are moved into the worker.
        let slirp = SlirpHandle(unsafe {
            slirp::slirp_new(
                &config,
                callback_table.as_ref(),
                callbacks.as_ref() as *const Callbacks as *mut c_void,
            )
        });
        if slirp.0.is_null() {
            return Err(RhetError::Internal("libslirp: slirp_new failed".into()));
        }
        let (frames, incoming) = mpsc::sync_channel(MAX_USER_TX_QUEUE);
        let running = Arc::new(AtomicBool::new(true));
        let wake_subscription = {
            let wake = Arc::downgrade(&wake_write);
            let running = Arc::clone(&running);
            clock.subscribe(move || {
                if running.load(Ordering::Relaxed) {
                    if let Some(wake) = wake.upgrade() {
                        wake.wake();
                    }
                }
            })
        };
        let worker = {
            let running = Arc::clone(&running);
            thread::spawn(move || {
                worker_loop(
                    slirp,
                    callback_table,
                    callbacks,
                    incoming,
                    wake_read,
                    running,
                )
            })
        };
        Ok(Self {
            frames,
            rx,
            running,
            wake: wake_write,
            clock,
            wake_subscription,
            worker: Some(worker),
        })
    }
}

impl NetBackend for UserBackend {
    fn transmit(&mut self, frame: &[u8]) {
        if frame.is_empty() || frame.len() > MAX_FRAME_LEN {
            return;
        }
        // Bounded queue: when the slirp worker falls behind, drop the frame
        // like a congested NIC instead of growing host memory without bound.
        if self.frames.try_send(frame.to_vec()).is_ok() {
            self.wake.wake();
        }
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        self.rx.lock_or_recover().pop_front()
    }
}

impl Drop for UserBackend {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.clock.unsubscribe(self.wake_subscription);
        self.wake.wake();
        if let Some(worker) = self.worker.take() {
            if let Err(payload) = worker.join() {
                let message = if let Some(message) = payload.downcast_ref::<&str>() {
                    (*message).to_string()
                } else if let Some(message) = payload.downcast_ref::<String>() {
                    message.clone()
                } else {
                    "unknown panic".to_string()
                };
                eprintln!("virtio-net: slirp worker panicked: {message}");
            }
        }
        {
            let mut rx = self.rx.lock_or_recover();
            rx.clear();
        }
    }
}

/// The libslirp handle, moved to the worker thread before first use.
struct SlirpHandle(*mut slirp::Slirp);

// SAFETY: the handle is created on the caller thread, moved into the worker
// before any libslirp call, and only dereferenced by that worker.
unsafe impl Send for SlirpHandle {}

/// State shared with libslirp callbacks.
struct Callbacks {
    rx: Arc<Mutex<VecDeque<Vec<u8>>>>,
    kicker: Arc<dyn RxKicker>,
    timers: Mutex<Vec<usize>>,
    clock: Clock,
}

struct Timer {
    callback: slirp::SlirpTimerCb,
    opaque: *mut c_void,
    expire_ms: AtomicI64,
}

fn config() -> slirp::SlirpConfig {
    let zero6 = slirp::in6_addr { s6_addr: [0; 16] };
    slirp::SlirpConfig {
        version: 1,
        restricted: 0,
        in_enabled: true,
        vnetwork: VNETWORK.into(),
        vnetmask: VNETMASK.into(),
        vhost: VHOST.into(),
        in6_enabled: false,
        vprefix_addr6: zero6,
        vprefix_len: 64,
        vhost6: zero6,
        vhostname: c"rhetsim".as_ptr(),
        tftp_server_name: std::ptr::null(),
        tftp_path: std::ptr::null(),
        bootfile: std::ptr::null(),
        vdhcp_start: VDHCP_START.into(),
        vnameserver: VNAMESERVER.into(),
        vnameserver6: zero6,
        vdnssearch: std::ptr::null_mut(),
        vdomainname: std::ptr::null(),
        if_mtu: 0,
        if_mru: 0,
        disable_host_loopback: false,
        enable_emu: false,
        outbound_addr: std::ptr::null(),
        outbound_addr6: std::ptr::null(),
        disable_dns: false,
        disable_dhcp: false,
    }
}

fn callback_table() -> slirp::SlirpCb {
    slirp::SlirpCb {
        send_packet: Some(send_packet),
        guest_error: Some(guest_error),
        clock_get_ns: Some(clock_get_ns),
        timer_new: Some(timer_new),
        timer_free: Some(timer_free),
        timer_mod: Some(timer_mod),
        register_poll_fd: Some(register_poll_fd),
        unregister_poll_fd: Some(unregister_poll_fd),
        notify: Some(notify),
    }
}

/// Owns the worker-thread libslirp state and releases it even if the worker
/// panics while unwinding; `_callback_table` stays alive until after cleanup.
struct WorkerGuard {
    slirp: SlirpHandle,
    _callback_table: Box<slirp::SlirpCb>,
    callbacks: Box<Callbacks>,
    _wake_read: OwnedFd,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.slirp.0.is_null() {
            // SAFETY: this worker owns the handle and no other thread uses it.
            unsafe { slirp::slirp_cleanup(self.slirp.0) };
        }
        let timers = std::mem::take(&mut *self.callbacks.timers.lock_or_recover());
        for address in timers {
            // SAFETY: every address came from `Box::into_raw` in `timer_new`.
            unsafe { drop(Box::from_raw(address as *mut Timer)) };
        }
    }
}

// The box is intentional: libslirp keeps a pointer to the table.
#[allow(clippy::boxed_local)]
fn worker_loop(
    slirp: SlirpHandle,
    callback_table: Box<slirp::SlirpCb>,
    callbacks: Box<Callbacks>,
    incoming: Receiver<Vec<u8>>,
    wake_read: OwnedFd,
    running: Arc<AtomicBool>,
) {
    let wake_read_fd = wake_read.as_raw_fd();
    let guard = WorkerGuard {
        slirp,
        _callback_table: callback_table,
        callbacks,
        _wake_read: wake_read,
    };
    let slirp = guard.slirp.0;
    let mut polls = PollState { fds: Vec::new() };
    while running.load(Ordering::Relaxed) {
        while let Ok(frame) = incoming.try_recv() {
            // SAFETY: the handle is valid and used only on this thread.
            unsafe { slirp::slirp_input(slirp, frame.as_ptr(), frame.len() as c_int) };
        }
        if !running.load(Ordering::Relaxed) {
            break;
        }
        let mut timeout = u32::MAX;
        polls.fds.clear();
        // SAFETY: the callbacks are synchronous and `polls` outlives them.
        unsafe {
            slirp::slirp_pollfds_fill(
                slirp,
                &mut timeout,
                Some(add_poll),
                &mut polls as *mut PollState as *mut c_void,
            )
        };
        let wake_index = polls.fds.len();
        polls.fds.push(libc::pollfd {
            fd: wake_read_fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let timeout = poll_timeout(timeout);
        // SAFETY: `polls.fds` is a valid array for the duration of the call.
        let count = unsafe {
            libc::poll(
                polls.fds.as_mut_ptr(),
                polls.fds.len() as libc::nfds_t,
                timeout,
            )
        };
        let select_error = if count < 0 {
            std::io::Error::last_os_error().kind() != ErrorKind::Interrupted
        } else {
            false
        };
        // SAFETY: the handle is valid; the callback context is `polls`.
        unsafe {
            slirp::slirp_pollfds_poll(
                slirp,
                c_int::from(select_error),
                Some(get_revents),
                &mut polls as *mut PollState as *mut c_void,
            )
        };
        if polls.fds[wake_index].revents != 0 {
            drain_wake(wake_read_fd);
        }
        fire_timers(&guard.callbacks);
    }
    drop(guard);
}

fn wake(fd: RawFd) {
    // SAFETY: the descriptor is valid until Drop closes it; EAGAIN means a
    // wake byte is already pending.
    unsafe {
        libc::write(fd, (&WAKE_BYTE as *const u8).cast(), 1);
    }
}

fn drain_wake(fd: RawFd) {
    let mut buffer = [0u8; 64];
    loop {
        // SAFETY: the buffer is writable and the fd is the pipe read end.
        let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count <= 0 {
            break;
        }
    }
}

struct PollState {
    fds: Vec<libc::pollfd>,
}

unsafe extern "C" fn add_poll(fd: c_int, events: c_int, opaque: *mut c_void) -> c_int {
    if opaque.is_null() {
        return -1;
    }
    // SAFETY: the opaque pointer is the `PollState` passed by worker_loop.
    let state = unsafe { &mut *(opaque as *mut PollState) };
    state.fds.push(libc::pollfd {
        fd,
        events: to_poll_events(events),
        revents: 0,
    });
    (state.fds.len() - 1) as c_int
}

unsafe extern "C" fn get_revents(index: c_int, opaque: *mut c_void) -> c_int {
    if opaque.is_null() || index < 0 {
        return 0;
    }
    // SAFETY: the opaque pointer is the `PollState` passed by worker_loop.
    let state = unsafe { &*(opaque as *const PollState) };
    state
        .fds
        .get(index as usize)
        .map_or(0, |poll| to_slirp_events(poll.revents))
}

fn to_poll_events(events: c_int) -> libc::c_short {
    let mut poll: libc::c_short = 0;
    if events & slirp::SLIRP_POLL_IN != 0 {
        poll |= libc::POLLIN;
    }
    if events & slirp::SLIRP_POLL_OUT != 0 {
        poll |= libc::POLLOUT;
    }
    if events & slirp::SLIRP_POLL_PRI != 0 {
        poll |= libc::POLLPRI;
    }
    poll
}

fn to_slirp_events(revents: libc::c_short) -> c_int {
    let mut events = 0;
    if revents & libc::POLLIN != 0 {
        events |= slirp::SLIRP_POLL_IN;
    }
    if revents & libc::POLLOUT != 0 {
        events |= slirp::SLIRP_POLL_OUT;
    }
    if revents & libc::POLLPRI != 0 {
        events |= slirp::SLIRP_POLL_PRI;
    }
    if revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
        events |= slirp::SLIRP_POLL_ERR;
    }
    if revents & libc::POLLHUP != 0 {
        events |= slirp::SLIRP_POLL_HUP;
    }
    events
}

/// Host poll timeout derived from libslirp's requested timeout.
///
/// libslirp computes its timeout from the simulation clock; simulation timers
/// are instead driven by the clock subscription wake pipe, so the host poll
/// only needs a bounded periodic fallback.
const MAX_HOST_POLL_MS: u32 = 1000;

fn poll_timeout(timeout: u32) -> c_int {
    if timeout == u32::MAX {
        -1
    } else {
        timeout.min(MAX_HOST_POLL_MS) as c_int
    }
}

fn simulation_now_ms(clock: &Clock) -> i64 {
    (clock.now_ns() / 1_000_000).min(i64::MAX as u64) as i64
}

fn fire_timers(callbacks: &Callbacks) {
    let now = simulation_now_ms(&callbacks.clock);
    let expired: Vec<(slirp::SlirpTimerCb, *mut c_void)> = {
        let timers = callbacks.timers.lock_or_recover();
        timers
            .iter()
            .filter_map(|&address| {
                // SAFETY: every address in the list is a live `Timer`.
                let timer = unsafe { &*(address as *const Timer) };
                if timer.expire_ms.load(Ordering::Relaxed) <= now {
                    timer.expire_ms.store(i64::MAX, Ordering::Relaxed);
                    Some((timer.callback, timer.opaque))
                } else {
                    None
                }
            })
            .collect()
    };
    for (callback, opaque) in expired {
        if let Some(callback) = callback {
            // SAFETY: the callback and its opaque are the values libslirp
            // registered in `timer_new`.
            unsafe { callback(opaque) };
        }
    }
}

unsafe extern "C" fn send_packet(buf: *const c_void, len: usize, opaque: *mut c_void) -> isize {
    if opaque.is_null() || buf.is_null() || len == 0 || len > MAX_FRAME_LEN {
        return -1;
    }
    // SAFETY: libslirp passes a readable buffer of `len` bytes.
    let frame = unsafe { std::slice::from_raw_parts(buf as *const u8, len) };
    // SAFETY: the opaque pointer is the `Callbacks` passed to `slirp_new`.
    let callbacks = unsafe { &*(opaque as *const Callbacks) };
    {
        let mut queue = callbacks.rx.lock_or_recover();
        if queue.len() < MAX_RX_QUEUE {
            queue.push_back(frame.to_vec());
            callbacks.kicker.kick();
        }
    }
    len as isize
}

unsafe extern "C" fn guest_error(msg: *const c_char, _opaque: *mut c_void) {
    if msg.is_null() {
        return;
    }
    // SAFETY: libslirp passes a NUL-terminated message.
    let message = unsafe { CStr::from_ptr(msg) };
    tracing::debug!(
        target: "rhetsim::slirp",
        message = %message.to_string_lossy(),
        "slirp guest error"
    );
}

unsafe extern "C" fn clock_get_ns(opaque: *mut c_void) -> i64 {
    if opaque.is_null() {
        return 0;
    }
    // SAFETY: the opaque pointer is the `Callbacks` passed to `slirp_new`.
    let callbacks = unsafe { &*(opaque as *const Callbacks) };
    callbacks.clock.now_ns().min(i64::MAX as u64) as i64
}

unsafe extern "C" fn timer_new(
    callback: slirp::SlirpTimerCb,
    callback_opaque: *mut c_void,
    opaque: *mut c_void,
) -> *mut c_void {
    let timer = Box::new(Timer {
        callback,
        opaque: callback_opaque,
        expire_ms: AtomicI64::new(i64::MAX),
    });
    let address = Box::into_raw(timer) as usize;
    if !opaque.is_null() {
        // SAFETY: the opaque pointer is the `Callbacks` passed to `slirp_new`.
        let callbacks = unsafe { &*(opaque as *const Callbacks) };
        {
            let mut timers = callbacks.timers.lock_or_recover();
            timers.push(address);
        }
    }
    address as *mut c_void
}

unsafe extern "C" fn timer_free(timer: *mut c_void, opaque: *mut c_void) {
    if timer.is_null() {
        return;
    }
    let address = timer as usize;
    if !opaque.is_null() {
        // SAFETY: the opaque pointer is the `Callbacks` passed to `slirp_new`.
        let callbacks = unsafe { &*(opaque as *const Callbacks) };
        {
            let mut timers = callbacks.timers.lock_or_recover();
            if let Some(position) = timers.iter().position(|&entry| entry == address) {
                timers.swap_remove(position);
            }
        }
    }
    // SAFETY: the pointer came from `Box::into_raw` in `timer_new`.
    unsafe { drop(Box::from_raw(timer as *mut Timer)) };
}

unsafe extern "C" fn timer_mod(timer: *mut c_void, expire_time: i64, _opaque: *mut c_void) {
    if timer.is_null() {
        return;
    }
    // SAFETY: libslirp passes a pointer created by `timer_new`.
    let timer = unsafe { &*(timer as *const Timer) };
    timer.expire_ms.store(expire_time, Ordering::Relaxed);
}

unsafe extern "C" fn register_poll_fd(_fd: c_int, _opaque: *mut c_void) {}

unsafe extern "C" fn unregister_poll_fd(_fd: c_int, _opaque: *mut c_void) {}

unsafe extern "C" fn notify(_opaque: *mut c_void) {}
