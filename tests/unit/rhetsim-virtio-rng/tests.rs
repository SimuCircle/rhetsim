use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio_api::VirtioBackend;
use rhetsim_virtio_api::VirtioDesc;
use rhetsim_virtio_api::VIRTIO_F_VERSION_1;
use rhetsim_virtio_rng::*;
use std::sync::{Arc, Mutex};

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

struct FixedSource(u8);

impl RngSource for FixedSource {
    fn fill(&mut self, buf: &mut [u8]) -> RhetResult<()> {
        buf.fill(self.0);
        Ok(())
    }
}

#[derive(Clone, Default)]
struct SharedSource(Arc<Mutex<Vec<u8>>>);

impl RngSource for SharedSource {
    fn fill(&mut self, buf: &mut [u8]) -> RhetResult<()> {
        buf.fill(0x5a);
        self.0.lock().unwrap().extend_from_slice(&[0x5a; 4]);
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

#[test]
fn oversized_descriptor_is_rejected_without_allocating() {
    let mem = TestMem::new(0x4000);
    let mut rng = VirtioRng::with_source(Box::new(FixedSource(0x5A)));
    let chain = [descriptor(0x2000, u32::MAX, true)];
    assert!(rng.handle(0, &chain, &mem).is_err());
}

#[test]
fn config_and_features() {
    let rng = VirtioRng::with_source(Box::new(FixedSource(0x5a)));
    assert_eq!(rng.device_type(), 4);
    assert_eq!(rng.features(), VIRTIO_F_VERSION_1);
    assert_eq!(rng.num_queues(), 1);
    assert_eq!(rng.config_read(0), 0);
}

#[test]
fn fills_every_writable_buffer() {
    let mut rng = VirtioRng::with_source(Box::new(FixedSource(0x5a)));
    let mem = TestMem::new(0x2000);
    let chain = [descriptor(0x1000, 16, true), descriptor(0x1100, 32, true)];
    assert_eq!(rng.handle(0, &chain, &mem).unwrap(), Some(48));
    assert_eq!(mem.read_guest(0x1000, 16).unwrap(), vec![0x5a; 16]);
    assert_eq!(mem.read_guest(0x1100, 32).unwrap(), vec![0x5a; 32]);
}

#[test]
fn urandom_fills_and_skips_read_only_buffers() {
    let mut rng = VirtioRng::new().unwrap();
    let mem = TestMem::new(0x2000);
    let chain = [descriptor(0x1000, 8, false), descriptor(0x1100, 16, true)];
    assert_eq!(rng.handle(0, &chain, &mem).unwrap(), Some(16));
    assert_eq!(mem.read_guest(0x1000, 8).unwrap(), vec![0; 8]);
    let random = mem.read_guest(0x1100, 16).unwrap();
    assert!(random.iter().any(|byte| *byte != 0));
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
    let mut rng = VirtioRng::with_source(Box::new(FixedSource(0x5a)));
    let mut state = Lcg(0x0bad_c0de_dead_beef);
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
    let lens = [0u32, 0, 1, 16, 0x1000, u32::MAX];
    for _ in 0..256 {
        let count = (state.next() % 5) as usize + 1;
        let mut chain = Vec::with_capacity(count);
        for _ in 0..count {
            let addr = addrs[(state.next() as usize) % addrs.len()];
            let len = lens[(state.next() as usize) % lens.len()];
            let writable = state.next() & 1 != 0;
            chain.push(descriptor(addr, len, writable));
        }
        let queue = [0u16, 1, 9][(state.next() as usize) % 3];
        let _ = rng.handle(queue, &chain, &mem);
    }
}

#[test]
fn shared_source_receives_fill_requests() {
    let source = SharedSource::default();
    let mut rng = VirtioRng::with_source(Box::new(source.clone()));
    let mem = TestMem::new(0x2000);
    let chain = [descriptor(0x1000, 4, true)];
    rng.handle(0, &chain, &mem).unwrap();
    assert_eq!(&*source.0.lock().unwrap(), &[0x5a; 4]);
}
