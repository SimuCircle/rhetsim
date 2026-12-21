use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio_api::RxKicker;
use rhetsim_virtio_api::VirtioBackend;
use rhetsim_virtio_api::VirtioDesc;
use rhetsim_virtio_api::VIRTIO_F_VERSION_1;
use rhetsim_virtio_console::*;
use std::io;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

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

#[derive(Clone, Default)]
struct SharedSink(Arc<Mutex<Vec<u8>>>);

impl Write for SharedSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct CountingKicker(Arc<AtomicUsize>);

impl RxKicker for CountingKicker {
    fn kick(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn descriptor(addr: u64, len: u32, writable: bool) -> VirtioDesc {
    VirtioDesc {
        addr,
        len,
        flags: if writable { VIRTQ_DESC_F_WRITE } else { 0 },
    }
}

#[test]
fn oversized_descriptor_is_rejected_without_allocating() {
    let mem = TestMem::new(0x4000);
    let console = VirtioConsole::with_input(
        Arc::new(ConsoleInput::default()),
        Box::new(SharedSink::default()),
    );
    let chain = [descriptor(0x2000, u32::MAX, true)];
    assert!(console.receive(&chain, &mem).is_err());
}

#[test]
fn config_and_features() {
    let console = VirtioConsole::new();
    assert_eq!(console.device_type(), 3);
    assert_eq!(
        console.features(),
        VIRTIO_F_VERSION_1 | VIRTIO_CONSOLE_F_SIZE
    );
    assert_eq!(console.num_queues(), 2);
    assert_eq!(console.rx_queue(), Some(0));
    assert_eq!(console.config_read(0), 1);
    assert_eq!(console.config_read(1), 0);
    assert_eq!(console.config_read(4), 80);
    assert_eq!(console.config_read(6), 24);
}

#[test]
fn transmit_is_written_to_the_sink() {
    let sink = SharedSink::default();
    let mut console = VirtioConsole::with_output(Box::new(sink.clone()));
    let mem = TestMem::new(0x2000);
    mem.write_guest(0x1000, b"hello").unwrap();
    mem.write_guest(0x1010, b" world").unwrap();
    let chain = [descriptor(0x1000, 5, false), descriptor(0x1010, 6, false)];
    assert_eq!(console.handle(1, &chain, &mem).unwrap(), Some(0));
    assert_eq!(&*sink.0.lock().unwrap(), b"hello world");
}

#[test]
fn receive_queue_without_input_keeps_buffers_queued() {
    let mut console = VirtioConsole::with_output(Box::new(SharedSink::default()));
    let mem = TestMem::new(0x2000);
    let chain = [descriptor(0x1000, 64, true)];
    assert_eq!(console.handle(0, &chain, &mem).unwrap(), None);
    assert_eq!(mem.read_guest(0x1000, 4).unwrap(), vec![0; 4]);
}

#[test]
fn receive_delivers_host_input() {
    let kicks = Arc::new(AtomicUsize::new(0));
    let input = Arc::new(ConsoleInput::with_kicker(Arc::new(CountingKicker(
        Arc::clone(&kicks),
    ))));
    let mut console =
        VirtioConsole::with_input(Arc::clone(&input), Box::new(SharedSink::default()));
    let mem = TestMem::new(0x2000);
    let chain = [descriptor(0x1000, 8, true)];
    input.push(b"hello");
    assert_eq!(kicks.load(Ordering::Relaxed), 1);
    assert_eq!(console.handle(0, &chain, &mem).unwrap(), Some(5));
    assert_eq!(mem.read_guest(0x1000, 5).unwrap(), b"hello".to_vec());
    assert_eq!(console.handle(0, &chain, &mem).unwrap(), None);
}

#[test]
fn receive_spans_descriptors() {
    let input = Arc::new(ConsoleInput::with_kicker(Arc::new(CountingKicker(
        Arc::new(AtomicUsize::new(0)),
    ))));
    let mut console =
        VirtioConsole::with_input(Arc::clone(&input), Box::new(SharedSink::default()));
    let mem = TestMem::new(0x3000);
    input.push(b"abcdefghij");
    let chain = [descriptor(0x1000, 4, true), descriptor(0x1100, 8, true)];
    assert_eq!(console.handle(0, &chain, &mem).unwrap(), Some(10));
    assert_eq!(mem.read_guest(0x1000, 4).unwrap(), b"abcd".to_vec());
    assert_eq!(mem.read_guest(0x1100, 6).unwrap(), b"efghij".to_vec());
}

#[test]
fn transmit_rejects_descriptor_above_cap_before_reading() {
    let mem = TestMem::new(0x2000);
    let mut console = VirtioConsole::with_output(Box::new(SharedSink::default()));
    let chain = [descriptor(0x1000, (1 << 20) + 1, false)];
    assert!(console.handle(1, &chain, &mem).is_err());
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
    let input = Arc::new(ConsoleInput::with_kicker(Arc::new(CountingKicker(
        Arc::new(AtomicUsize::new(0)),
    ))));
    let mut console =
        VirtioConsole::with_input(Arc::clone(&input), Box::new(SharedSink::default()));
    let mut rng = Lcg(0xf00d_face_cafe_beef);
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
    let lens = [0u32, 1, 4, 64, 0x1000, (1 << 20) + 1, u32::MAX];
    for iteration in 0..256 {
        let count = (rng.next() % 5) as usize + 1;
        let mut chain = Vec::with_capacity(count);
        for _ in 0..count {
            let addr = addrs[(rng.next() as usize) % addrs.len()];
            let len = lens[(rng.next() as usize) % lens.len()];
            let writable = rng.next() & 1 != 0;
            chain.push(descriptor(addr, len, writable));
        }
        if iteration % 8 == 0 {
            input.push(b"fuzz");
        }
        let queue = [0u16, 1, 9][(rng.next() as usize) % 3];
        let _ = console.handle(queue, &chain, &mem);
    }
}

#[test]
fn receive_large_descriptor_with_small_input_is_bounded() {
    let input = Arc::new(ConsoleInput::with_kicker(Arc::new(CountingKicker(
        Arc::new(AtomicUsize::new(0)),
    ))));
    let mut console =
        VirtioConsole::with_input(Arc::clone(&input), Box::new(SharedSink::default()));
    let mem = TestMem::new(0x4000);
    input.push(b"hello");
    let chain = [descriptor(0x1000, 1 << 20, true)];
    assert_eq!(console.handle(0, &chain, &mem).unwrap(), Some(5));
    assert_eq!(mem.read_guest(0x1000, 5).unwrap(), b"hello".to_vec());
}
