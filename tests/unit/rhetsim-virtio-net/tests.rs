use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio_api::VirtioBackend;
use rhetsim_virtio_api::VirtioDesc;
use rhetsim_virtio_api::VIRTIO_NET_F_MAC;
use rhetsim_virtio_net::*;
use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

struct TestMem {
    data: Mutex<Vec<u8>>,
}

impl TestMem {
    fn new(size: usize) -> Self {
        Self {
            data: Mutex::new(vec![0; size]),
        }
    }
}

impl GuestMem for TestMem {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let data = self.data.lock().unwrap();
        let start = addr as usize;
        let end = start
            .checked_add(len)
            .ok_or_else(|| RhetError::InvalidConfig("guest read overflow".into()))?;
        data.get(start..end)
            .map(|slice| slice.to_vec())
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    fn write_guest(&self, addr: u64, bytes: &[u8]) -> RhetResult<()> {
        let mut data = self.data.lock().unwrap();
        let start = addr as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or_else(|| RhetError::InvalidConfig("guest write overflow".into()))?;
        let slice = data
            .get_mut(start..end)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        slice.copy_from_slice(bytes);
        Ok(())
    }
}

fn descriptor(addr: u64, len: u32, writable: bool) -> VirtioDesc {
    VirtioDesc {
        addr,
        len,
        flags: if writable { VIRTQ_DESC_F_WRITE } else { 0 },
    }
}

fn null_kicker() -> Arc<dyn RxKicker> {
    Arc::new(NullKicker)
}

#[test]
fn loopback_delivers_tx_frames_to_rx() {
    let mem = TestMem::new(0x4000);
    let frame = b"RHETSIM_VIRTIO_NET_RX_OK";
    let mut packet = vec![0u8; VIRTIO_NET_HDR_LEN];
    packet.extend_from_slice(frame);
    mem.write_guest(0x1000, &packet).unwrap();

    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        NetBackendKind::Loopback,
        null_kicker(),
    )
    .unwrap();
    let tx = [descriptor(0x1000, packet.len() as u32, false)];
    assert_eq!(net.handle(1, &tx, &mem).unwrap(), Some(0));

    let rx = [descriptor(0x2000, 2048, true)];
    assert_eq!(
        net.handle(0, &rx, &mem).unwrap(),
        Some((VIRTIO_NET_HDR_LEN + frame.len()) as u32)
    );
    let received = mem
        .read_guest(0x2000, VIRTIO_NET_HDR_LEN + frame.len())
        .unwrap();
    assert_eq!(&received[..VIRTIO_NET_HDR_LEN], &[0u8; VIRTIO_NET_HDR_LEN]);
    assert_eq!(&received[VIRTIO_NET_HDR_LEN..], frame);
    let stats = net.stats();
    assert_eq!(stats.frames_tx, 1);
    assert_eq!(stats.bytes_tx, frame.len() as u64);
    assert_eq!(stats.frames_rx, 1);
    assert_eq!(stats.bytes_rx, frame.len() as u64);
}

#[test]
fn rx_without_a_frame_leaves_the_buffer_available() {
    let mem = TestMem::new(0x4000);
    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        NetBackendKind::Null,
        null_kicker(),
    )
    .unwrap();
    let rx = [descriptor(0x2000, 2048, true)];
    assert_eq!(net.handle(0, &rx, &mem).unwrap(), None);
}

#[test]
fn tx_frame_can_span_descriptors() {
    let mem = TestMem::new(0x4000);
    let frame = b"split frame";
    let mut packet = vec![0u8; VIRTIO_NET_HDR_LEN];
    packet.extend_from_slice(frame);
    mem.write_guest(0x1000, &packet[..5]).unwrap();
    mem.write_guest(0x1100, &packet[5..]).unwrap();

    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        NetBackendKind::Loopback,
        null_kicker(),
    )
    .unwrap();
    let tx = [
        descriptor(0x1000, 5, false),
        descriptor(0x1100, (packet.len() - 5) as u32, false),
    ];
    assert_eq!(net.handle(1, &tx, &mem).unwrap(), Some(0));

    let rx = [descriptor(0x2000, 8, true), descriptor(0x2100, 2048, true)];
    assert_eq!(
        net.handle(0, &rx, &mem).unwrap(),
        Some((VIRTIO_NET_HDR_LEN + frame.len()) as u32)
    );
    let first = mem.read_guest(0x2000, 8).unwrap();
    assert_eq!(first, [0u8; 8]);
    let second = mem
        .read_guest(0x2100, VIRTIO_NET_HDR_LEN + frame.len() - 8)
        .unwrap();
    assert_eq!(&second[VIRTIO_NET_HDR_LEN - 8..], frame);
}

#[test]
fn parses_backend_descriptions() {
    assert_eq!(NetBackendKind::parse("null"), Some(NetBackendKind::Null));
    assert_eq!(
        NetBackendKind::parse("loopback"),
        Some(NetBackendKind::Loopback)
    );
    assert_eq!(
        NetBackendKind::parse("socket-connect:127.0.0.1:4444"),
        Some(NetBackendKind::SocketConnect("127.0.0.1:4444".into()))
    );
    assert_eq!(
        NetBackendKind::parse("socket-listen:127.0.0.1:4444"),
        Some(NetBackendKind::SocketListen("127.0.0.1:4444".into()))
    );
    assert_eq!(
        NetBackendKind::parse("tap:rhet0"),
        Some(NetBackendKind::Tap(Some("rhet0".into())))
    );
    assert_eq!(
        NetBackendKind::parse("tap"),
        Some(NetBackendKind::Tap(None))
    );
    assert_eq!(NetBackendKind::parse("user"), Some(NetBackendKind::User));
    assert_eq!(NetBackendKind::parse("slirp"), Some(NetBackendKind::User));
    assert_eq!(NetBackendKind::parse("bogus"), None);
}

#[test]
fn socket_connect_exchanges_frames() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let echo = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let frame = read_frame(&mut stream).unwrap().unwrap();
        let mut packet = Vec::new();
        packet.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        packet.extend_from_slice(&frame);
        stream.write_all(&packet).unwrap();
    });

    let mut backend = NetBackendKind::SocketConnect(address)
        .build(Arc::new(NullKicker))
        .unwrap();
    let frame = b"RHETSIM_SOCKET_FRAME";
    backend.transmit(frame);
    let mut received = None;
    for _ in 0..200 {
        if let Some(frame) = backend.receive() {
            received = Some(frame);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(received.as_deref(), Some(frame.as_slice()));
    drop(backend);
    echo.join().unwrap();
}

#[test]
fn exposes_mac_and_one_queue_pair() {
    let net = VirtioNet::new([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
    assert_eq!(net.device_type(), 1);
    assert_eq!(net.num_queues(), 2);
    assert_ne!(net.features() & VIRTIO_NET_F_MAC, 0);
    assert_eq!(net.config_read(0), 0x52);
    assert_eq!(net.config_read(9), 0);
}

#[test]
fn tx_rejects_oversized_descriptor_and_total_length() {
    let mem = TestMem::new(200_000);
    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        NetBackendKind::Loopback,
        null_kicker(),
    )
    .unwrap();
    let max_packet = 65535 + VIRTIO_NET_HDR_LEN;
    let giant = (max_packet + 1) as u32;
    let tx = [descriptor(0, giant, false)];
    assert!(net.handle(1, &tx, &mem).is_err());

    let tx = [
        descriptor(0, 40_000, false),
        descriptor(40_000, (max_packet - 40_000 + 1) as u32, false),
    ];
    assert!(net.handle(1, &tx, &mem).is_err());
    assert_eq!(net.stats().frames_tx, 0);
}

#[test]
fn loopback_rx_queue_is_bounded_and_drops_oversized_frames() {
    let mut backend = NetBackendKind::Loopback.build(null_kicker()).unwrap();
    let frame = vec![0xABu8; 64];
    for _ in 0..(MAX_RX_QUEUE + 8) {
        backend.transmit(&frame);
    }
    let mut queued = 0;
    while backend.receive().is_some() {
        queued += 1;
    }
    assert_eq!(queued, MAX_RX_QUEUE);
    backend.transmit(&vec![0u8; 65_536]);
    assert!(backend.receive().is_none());
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn randomized_descriptor_chains_do_not_panic() {
    let mem = TestMem::new(0x4000);
    mem.write_guest(0x1000, &[0u8; VIRTIO_NET_HDR_LEN]).unwrap();
    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
        NetBackendKind::Null,
        null_kicker(),
    )
    .unwrap();
    let mut rng = Lcg(0x1234_5678_9abc_def1);
    let addrs = [
        0u64,
        0x100,
        0x1000,
        0x2000,
        0x4000,
        u64::MAX - 2,
        u64::MAX,
        1 << 63,
    ];
    let lens = [0u32, 1, 12, 64, 0x1000, u32::MAX];
    for iteration in 0..256 {
        let count = (rng.next() % 5) as usize + 1;
        let mut chain = Vec::with_capacity(count);
        for _ in 0..count {
            let addr = addrs[(rng.next() as usize) % addrs.len()];
            let len = lens[(rng.next() as usize) % lens.len()];
            let writable = rng.next() & 1 != 0;
            chain.push(descriptor(addr, len, writable));
        }
        if iteration % 4 == 0 {
            let mut packet = vec![0u8; VIRTIO_NET_HDR_LEN];
            packet.extend_from_slice(b"fuzz");
            mem.write_guest(0x1000, &packet).unwrap();
            chain[0] = descriptor(0x1000, packet.len() as u32, false);
        }
        let queue = [0u16, 1, 7][(rng.next() as usize) % 3];
        let _ = net.handle(queue, &chain, &mem);
    }
}

#[test]
fn socket_transmit_does_not_block_on_stalled_peer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let stall = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_millis(300));
        let _ = stream.set_nonblocking(true);
    });
    let mut backend = NetBackendKind::SocketConnect(address)
        .build(Arc::new(NullKicker))
        .unwrap();
    let frame = vec![0xABu8; 30_000];
    let start = std::time::Instant::now();
    for _ in 0..(MAX_SOCKET_TX_QUEUE * 4) {
        backend.transmit(&frame);
    }
    assert!(
        start.elapsed() < Duration::from_millis(200),
        "socket transmit blocked on a stalled peer"
    );
    drop(backend);
    stall.join().unwrap();
}

#[test]
fn rx_buffer_too_small_keeps_frame_for_a_later_larger_buffer() {
    let mem = TestMem::new(0x4000);
    let frame = b"KEEP_ME";
    let mut packet = vec![0u8; VIRTIO_NET_HDR_LEN];
    packet.extend_from_slice(frame);
    mem.write_guest(0x1000, &packet).unwrap();

    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        NetBackendKind::Loopback,
        null_kicker(),
    )
    .unwrap();
    let tx = [descriptor(0x1000, packet.len() as u32, false)];
    assert_eq!(net.handle(1, &tx, &mem).unwrap(), Some(0));

    // Too small for header + frame: complete the chain with used_len = 0 so
    // the available ring advances, while keeping the frame queued.
    let small = [descriptor(0x2000, 4, true)];
    assert_eq!(net.handle(0, &small, &mem).unwrap(), Some(0));
    assert_eq!(net.stats().frames_rx, 0);

    let large = [descriptor(0x2200, 2048, true)];
    assert_eq!(
        net.handle(0, &large, &mem).unwrap(),
        Some((VIRTIO_NET_HDR_LEN + frame.len()) as u32)
    );
    let received = mem
        .read_guest(0x2200, VIRTIO_NET_HDR_LEN + frame.len())
        .unwrap();
    assert_eq!(&received[VIRTIO_NET_HDR_LEN..], frame);
    assert_eq!(net.stats().frames_rx, 1);
    assert_eq!(net.stats().bytes_rx, frame.len() as u64);
}

#[test]
fn small_rx_chain_advances_ring_and_later_large_chain_delivers() {
    use rhetsim_virtio::virtqueue::{process_available, VirtQueueRings};

    let mem = TestMem::new(0x8000);
    let frame = b"RING_RX_FRAME";
    let mut packet = vec![0u8; VIRTIO_NET_HDR_LEN];
    packet.extend_from_slice(frame);
    mem.write_guest(0x1000, &packet).unwrap();

    let mut net = VirtioNet::with_kind(
        [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        NetBackendKind::Loopback,
        null_kicker(),
    )
    .unwrap();
    let tx = [descriptor(0x1000, packet.len() as u32, false)];
    assert_eq!(net.handle(1, &tx, &mem).unwrap(), Some(0));

    let desc_table = 0x2000u64;
    let avail = 0x2400u64;
    let used = 0x2500u64;
    let write_desc = |slot: u64, addr: u64, len: u32| {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&addr.to_le_bytes());
        bytes[8..12].copy_from_slice(&len.to_le_bytes());
        bytes[12..14].copy_from_slice(&VIRTQ_DESC_F_WRITE.to_le_bytes());
        mem.write_guest(desc_table + slot * 16, &bytes).unwrap();
    };
    // Head 0 is too small; head 1 is large enough for the pending frame.
    write_desc(0, 0x3000, 4);
    write_desc(1, 0x3200, 2048);
    mem.write_guest(avail + 2, &2u16.to_le_bytes()).unwrap();
    mem.write_guest(avail + 4, &0u16.to_le_bytes()).unwrap();
    mem.write_guest(avail + 6, &1u16.to_le_bytes()).unwrap();

    let rings = VirtQueueRings {
        queue_index: 0,
        size: 8,
        desc: desc_table,
        avail,
        used,
    };
    let (last_avail, processed) = process_available(&mut net, &mem, rings, 0);
    assert_eq!(last_avail, 2);
    assert!(processed);
    let used_idx = u16::from_le_bytes(mem.read_guest(used + 2, 2).unwrap().try_into().unwrap());
    assert_eq!(used_idx, 2, "both chains completed");
    let first = mem.read_guest(used + 4, 8).unwrap();
    assert_eq!(u32::from_le_bytes(first[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(first[4..8].try_into().unwrap()), 0);
    let second = mem.read_guest(used + 12, 8).unwrap();
    assert_eq!(u32::from_le_bytes(second[0..4].try_into().unwrap()), 1);
    assert_eq!(
        u32::from_le_bytes(second[4..8].try_into().unwrap()),
        (VIRTIO_NET_HDR_LEN + frame.len()) as u32
    );
    let received = mem
        .read_guest(0x3200 + VIRTIO_NET_HDR_LEN as u64, frame.len())
        .unwrap();
    assert_eq!(&received, frame);
    assert_eq!(net.stats().frames_rx, 1);
    assert_eq!(net.stats().bytes_rx, frame.len() as u64);
}
