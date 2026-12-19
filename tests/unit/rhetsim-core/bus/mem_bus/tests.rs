use rhetsim_core::bus::mem_bus::*;
use rhetsim_core::checker::{CheckerMode, MemChecker};
use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::access_mask;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::mem::MemAttrs;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::security::MemSecurity;
use rhetsim_core::security::SecurityWorld;
use std::sync::Arc;
use std::sync::RwLock;

struct TestRam {
    base: u64,
    data: RwLock<Vec<u8>>,
}

impl TestRam {
    fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            data: RwLock::new(vec![0u8; size]),
        }
    }
}

impl MemTarget for TestRam {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.data.read().expect("test ram").len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let data = self.data.read().expect("test ram");
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[offset as usize + i]) << (i * 8);
        }
        Ok(value & access_mask(size))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        let mut data = self.data.write().expect("test ram");
        for i in 0..size as usize {
            data[offset as usize + i] = (val >> (i * 8)) as u8;
        }
        Ok(())
    }
}

#[test]
fn world_checks_are_enforced_on_read_write() {
    let mut bus = MemBus::new("secure");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs {
            security: MemSecurity::Secure,
            ..MemAttrs::rw()
        },
        None,
    )
    .expect("map secure");
    // Normal world is rejected on reads and writes.
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Normal)
        .is_err());
    assert!(bus
        .write(0x1000, MemAccessSize::U32, 1, 0, SecurityWorld::Normal)
        .is_err());
    // Secure and Root worlds may access.
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Secure)
        .is_ok());
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Root)
        .is_ok());
    // Realm is not Secure: rejected.
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Realm)
        .is_err());
}

#[test]
fn range_access_checks_world_per_chunk() {
    let mut bus = MemBus::new("mixed");
    bus.map(
        Arc::new(TestRam::new(0x1000, 8)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map nonsecure");
    bus.map(
        Arc::new(TestRam::new(0x1008, 8)) as Arc<dyn MemTarget>,
        0x1008,
        MemAttrs {
            security: MemSecurity::Secure,
            ..MemAttrs::rw()
        },
        None,
    )
    .expect("map secure");
    // A range crossing into the Secure mapping fails for Normal and
    // performs no partial write (nothing lands in either mapping).
    assert!(bus
        .write_bytes(0x1004, &[9u8; 12], 0, SecurityWorld::Normal)
        .is_err());
    assert_eq!(
        bus.read_bytes(0x1004, 4, 0, SecurityWorld::Root)
            .expect("read first mapping"),
        vec![0u8; 4],
        "no partial write before the rejected chunk"
    );
    assert!(bus
        .read_bytes(0x1004, 12, 0, SecurityWorld::Normal)
        .is_err());
    // Root reads the whole range across both mappings.
    assert!(bus.read_bytes(0x1004, 12, 0, SecurityWorld::Root).is_ok());
}

#[test]
fn hard_rules_reject_regardless_of_checker_mode() {
    let mut bus = MemBus::new("hard");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::ro(),
        None,
    )
    .expect("map ro");
    for mode in [CheckerMode::Off, CheckerMode::Warn] {
        let bus = {
            let checker = Arc::new(MemChecker::new(mode));
            bus.set_checker(checker);
            &bus
        };
        // Read-only write stays rejected even though the checker records
        // or ignores the violation instead of failing the access.
        assert!(
            bus.write(0x1000, MemAccessSize::U32, 1, 0, SecurityWorld::Root)
                .is_err(),
            "{mode:?}: read-only write must be rejected"
        );
        // Out-of-bounds stays rejected too.
        assert!(
            bus.read(0x1000 + 0x100, MemAccessSize::U32, 0, SecurityWorld::Root)
                .is_err(),
            "{mode:?}: out-of-bounds read must be rejected"
        );
    }
}

#[test]
fn realm_mapping_needs_realm_or_root() {
    let mut bus = MemBus::new("realm");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs {
            security: MemSecurity::Realm,
            ..MemAttrs::rw()
        },
        None,
    )
    .expect("map realm");
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Normal)
        .is_err());
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Secure)
        .is_err());
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Realm)
        .is_ok());
    assert!(bus
        .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Root)
        .is_ok());
}

#[test]
fn test_map_unmap() {
    let bus = MemBus::new("test");
    assert!(bus.dump_mappings(None).is_empty());
}

#[test]
fn byte_ranges_split_at_mapping_boundaries() {
    let mut bus = MemBus::new("test");
    bus.map(
        Arc::new(TestRam::new(0x1000, 8)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map first");
    bus.map(
        Arc::new(TestRam::new(0x1008, 8)) as Arc<dyn MemTarget>,
        0x1008,
        MemAttrs::rw(),
        None,
    )
    .expect("map second");
    let payload = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    bus.write_bytes(0x1004, &payload, 0, SecurityWorld::Normal)
        .expect("write range");
    assert_eq!(
        bus.read_bytes(0x1004, 12, 0, SecurityWorld::Normal)
            .expect("read range"),
        payload
    );
    assert_eq!(
        bus.read(0x1008, MemAccessSize::U8, 0, SecurityWorld::Normal)
            .expect("read byte"),
        5
    );
}

#[test]
fn byte_range_unmapped_errors() {
    let bus = MemBus::new("test");
    assert!(bus.read_bytes(0x2000, 4, 0, SecurityWorld::Normal).is_err());
    assert!(bus
        .write_bytes(0x2000, &[0; 4], 0, SecurityWorld::Normal)
        .is_err());
}
#[test]
fn dynamic_mappings_route_and_unmap() {
    let bus = MemBus::new("dyn");
    let ram = std::sync::Arc::new(TestRam::new(0, 0x1000));
    bus.map_dynamic(ram.clone(), 0x2000, MemAttrs::rw(), None)
        .expect("dynamic map");
    bus.write(
        0x2010,
        MemAccessSize::U32,
        0x1234_5678,
        0,
        SecurityWorld::Normal,
    )
    .expect("write dynamic");
    assert_eq!(
        bus.read(0x2010, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect("read dynamic"),
        0x1234_5678
    );
    assert!(bus.dump_mappings(None).iter().any(|m| m.base == 0x2000));
    assert!(bus
        .map_dynamic(ram.clone(), 0x2000, MemAttrs::rw(), None)
        .is_err());
    bus.unmap_dynamic(0x2000).expect("unmap dynamic");
    assert!(bus
        .read(0x2010, MemAccessSize::U32, 0, SecurityWorld::Normal)
        .is_err());
}
