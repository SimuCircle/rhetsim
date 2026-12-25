use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::ComponentCategory;
use rhetsim_virtio_api::VirtioBackend;
use rhetsim_virtio_api::VirtioDesc;
use rhetsim_virtio_api::VIRTIO_F_VERSION_1;
use rhetsim_virtio_blk::*;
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
    let mut blk = VirtioBlk::new(vec![0u8; 1024]);
    let header = [0u8; 16];
    mem.write_guest(0x1000, &header).unwrap();
    // Read path: a >16MiB buffer descriptor fails the request (status=1)
    // instead of attempting the allocation.
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x2000, u32::MAX, true),
        descriptor(0x2200, 1, true),
    ];
    let result = blk.handle(0, &chain, &mem).unwrap();
    let Some(written) = result else {
        panic!("request should complete with a status byte");
    };
    assert_eq!(written, 1, "only the status byte is written");
    assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![1], "status=1");
    // Write path: oversized source descriptor is an error, no allocation.
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&1u32.to_le_bytes());
    mem.write_guest(0x1000, &header).unwrap();
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x3000, u32::MAX, false),
        descriptor(0x2200, 1, true),
    ];
    assert!(blk.handle(0, &chain, &mem).is_err());
}

#[test]
fn malformed_header_and_status_descriptors_are_rejected() {
    let mem = TestMem::new(0x4000);
    let mut blk = VirtioBlk::new(vec![0; 1024]);
    let header = [0u8; 16];
    mem.write_guest(0x1000, &header).unwrap();

    // Writable or too-short header.
    assert!(blk
        .handle(
            0,
            &[descriptor(0x1000, 16, true), descriptor(0x2200, 1, true)],
            &mem
        )
        .is_err());
    assert!(blk
        .handle(
            0,
            &[descriptor(0x1000, 8, false), descriptor(0x2200, 1, true)],
            &mem
        )
        .is_err());
    // No device-writable status after the header.
    assert!(blk
        .handle(
            0,
            &[descriptor(0x1000, 16, false), descriptor(0x2000, 4, false)],
            &mem
        )
        .is_err());
    // Status must be the final chain entry.
    assert!(blk
        .handle(
            0,
            &[
                descriptor(0x1000, 16, false),
                descriptor(0x2200, 1, true),
                descriptor(0x2000, 4, false),
            ],
            &mem
        )
        .is_err());
    // Zero-length status descriptor.
    assert!(blk
        .handle(
            0,
            &[descriptor(0x1000, 16, false), descriptor(0x2200, 0, true)],
            &mem
        )
        .is_err());
}

#[test]
fn chain_and_notify_transfer_budgets_are_enforced() {
    let mem = TestMem::new(0x4000);
    let mut blk = VirtioBlk::new(vec![0; 4096]);
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&4u32.to_le_bytes()); // FLUSH
    mem.write_guest(0x1000, &header).unwrap();
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x2000, 16 << 20, false),
        descriptor(0x2200, 1, true),
    ];
    blk.begin_notify();
    for _ in 0..4 {
        assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(1));
    }
    let error = blk
        .handle(0, &chain, &mem)
        .expect_err("per-notify budget must reject the fifth chain");
    assert!(matches!(error, RhetError::InvalidConfig(_)), "{error}");
    blk.begin_notify();
    assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(1));

    // Per-chain total over the budget fails closed (read path reports IOERR).
    header[0..4].copy_from_slice(&0u32.to_le_bytes());
    mem.write_guest(0x1000, &header).unwrap();
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x2000, 8 << 20, true),
        descriptor(0x2000, (8 << 20) + 1, true),
        descriptor(0x2200, 1, true),
    ];
    blk.begin_notify();
    assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(1));
    assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![VIRTIO_BLK_S_IOERR]);
}

#[test]
fn capacity_and_features() {
    let blk = VirtioBlk::new(vec![0; 4096]);
    assert_eq!(blk.device_type(), 2);
    assert_eq!(blk.features(), VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_FLUSH);
    assert_eq!(blk.config_read(0), 8);
    assert_eq!(blk.config_read(8), 0);
}

#[test]
fn block_requests_read_and_write() {
    let mem = TestMem::new(0x4000);
    let mut blk = VirtioBlk::new(vec![0xabu8; 1024]);

    // IN request from sector 0.
    let header = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    mem.write_guest(0x1000, &header).unwrap();
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x2000, 512, true),
        descriptor(0x2200, 1, true),
    ];
    assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(513));
    assert_eq!(mem.read_guest(0x2000, 512).unwrap(), vec![0xab; 512]);
    assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![0]);

    // OUT request overwrites sector 0 and is visible to a later IN.
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&1u32.to_le_bytes());
    mem.write_guest(0x1000, &header).unwrap();
    mem.write_guest(0x3000, &[0xcdu8; 512]).unwrap();
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x3000, 512, false),
        descriptor(0x2200, 1, true),
    ];
    assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(1));
    assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![0]);

    let header = [0u8; 16];
    mem.write_guest(0x1000, &header).unwrap();
    let chain = [
        descriptor(0x1000, 16, false),
        descriptor(0x2000, 512, true),
        descriptor(0x2200, 1, true),
    ];
    assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(513));
    assert_eq!(mem.read_guest(0x2000, 512).unwrap(), vec![0xcd; 512]);
}

#[test]
fn class_metadata_and_config_validation() {
    let class = virtio_blk_class().expect("virtio-blk class");
    assert_eq!(class.kind, "rhetsim-io-virtio-blk");
    assert_eq!(class.category, ComponentCategory::Storage);
    assert!(class
        .caps
        .contains(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE));
    assert!(class
        .validate_config_value(&serde_json::json!({"backend": "memory", "size": 4096}))
        .is_ok());
    // Legacy `disk` key remains accepted as an alias for `path`.
    assert!(class
        .validate_config_value(&serde_json::json!({"disk": "disk.img"}))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"backend": "file"}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"backend": "bogus", "path": "x"}))
        .is_err());
}

#[test]
fn pci_class_metadata() {
    let class = virtio_blk_pci_class().expect("virtio-blk PCI class");
    assert_eq!(class.kind, "rhetsim-io-virtio-blk-pci");
    assert_eq!(class.category, ComponentCategory::Storage);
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
    mem.write_guest(0x1000, &[0u8; 16]).unwrap();
    let mut blk = VirtioBlk::new(vec![0x5a; 4096]);
    let mut rng = Lcg(0x9e37_79b9_7f4a_7c15);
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
    let lens = [0u32, 1, 16, 512, 0x1000, u32::MAX];
    for iteration in 0..256 {
        let count = (rng.next() % 6) as usize + 1;
        let mut chain = Vec::with_capacity(count);
        for _ in 0..count {
            let addr = addrs[(rng.next() as usize) % addrs.len()];
            let len = lens[(rng.next() as usize) % lens.len()];
            let writable = rng.next() & 1 != 0;
            chain.push(descriptor(addr, len, writable));
        }
        if iteration % 3 == 0 {
            let mut header = [0u8; 16];
            let request = [0u32, 1, 2, 4, 9][(rng.next() as usize) % 5];
            header[0..4].copy_from_slice(&request.to_le_bytes());
            header[8..16].copy_from_slice(&(rng.next() % 16).to_le_bytes());
            mem.write_guest(0x1000, &header).unwrap();
            chain[0] = descriptor(0x1000, 16, false);
        }
        let _ = blk.handle(0, &chain, &mem);
    }
}

#[test]
fn unsupported_request_type_returns_unsupp() {
    let mem = TestMem::new(0x4000);
    let mut blk = VirtioBlk::new(vec![0x11; 1024]);
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&9u32.to_le_bytes()); // GET_ID (unsupported)
    mem.write_guest(0x1000, &header).unwrap();
    let chain = [descriptor(0x1000, 16, false), descriptor(0x2200, 1, true)];
    assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(1));
    assert_eq!(
        mem.read_guest(0x2200, 1).unwrap(),
        vec![VIRTIO_BLK_S_UNSUPP]
    );
}
