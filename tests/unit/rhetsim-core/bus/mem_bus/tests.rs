use rhetsim_core::bus::mem_bus::*;
use rhetsim_core::checker::{CheckerMode, MemChecker};
use rhetsim_core::dma_port::{DMA_CHUNK_BYTES, MAX_DMA_BYTES};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::mem::access_mask;
use rhetsim_core::mem::AtomicOp;
use rhetsim_core::mem::MemAccessKind;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::mem::MemAttrs;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::security::MemSecurity;
use rhetsim_core::security::SecurityWorld;
use std::sync::Arc;
use std::sync::Mutex;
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

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().expect("test ram");
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[offset as usize + i]) << (i * 8);
        }
        Ok(value & access_mask(size))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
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

#[test]
fn unaligned_accesses_still_enforce_bounds_and_permissions() {
    let mut bus = MemBus::new("unaligned");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map rw");
    bus.map(
        Arc::new(TestRam::new(0x2000, 0x100)) as Arc<dyn MemTarget>,
        0x2000,
        MemAttrs::ro(),
        None,
    )
    .expect("map ro");

    // Misaligned accesses inside a valid rw mapping still work.
    bus.write(
        0x1001,
        MemAccessSize::U32,
        0x1122_3344,
        0,
        SecurityWorld::Normal,
    )
    .expect("misaligned in-bounds write");
    assert_eq!(
        bus.read(0x1001, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect("misaligned in-bounds read"),
        0x1122_3344
    );

    // Misaligned accesses must not skip bounds checks.
    let error = bus
        .read(0x10ff, MemAccessSize::U32, 0, SecurityWorld::Normal)
        .expect_err("misaligned out-of-bounds read");
    assert!(
        matches!(error, RhetError::AddressNotMapped(0x10ff)),
        "{error}"
    );
    let error = bus
        .write(0x10ff, MemAccessSize::U32, 1, 0, SecurityWorld::Normal)
        .expect_err("misaligned out-of-bounds write");
    assert!(
        matches!(error, RhetError::AddressNotMapped(0x10ff)),
        "{error}"
    );

    // Misaligned accesses must not skip write permission checks.
    let error = bus
        .write(0x2001, MemAccessSize::U32, 1, 0, SecurityWorld::Normal)
        .expect_err("misaligned read-only write");
    assert!(matches!(error, RhetError::PermissionDenied(_)), "{error}");
}

#[test]
fn atomic_ops_require_both_read_and_write_permissions() {
    let mut bus = MemBus::new("atomic-perms");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs {
            readable: false,
            writable: true,
            ..MemAttrs::rw()
        },
        None,
    )
    .expect("map write-only");
    bus.map(
        Arc::new(TestRam::new(0x2000, 0x100)) as Arc<dyn MemTarget>,
        0x2000,
        MemAttrs::ro(),
        None,
    )
    .expect("map read-only");
    bus.map(
        Arc::new(TestRam::new(0x3000, 0x100)) as Arc<dyn MemTarget>,
        0x3000,
        MemAttrs::rw(),
        None,
    )
    .expect("map rw");

    // Write-only mappings cannot be read atomically or via RMW/CAS.
    for error in [
        bus.atomic_load(0x1000, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect_err("atomic load from write-only"),
        bus.atomic_rmw(
            0x1000,
            MemAccessSize::U32,
            AtomicOp::Add,
            1,
            0,
            SecurityWorld::Normal,
        )
        .expect_err("atomic rmw on write-only"),
        bus.atomic_cas(0x1000, MemAccessSize::U32, 0, 1, 0, SecurityWorld::Normal)
            .expect_err("atomic cas on write-only"),
    ] {
        assert!(matches!(error, RhetError::PermissionDenied(_)), "{error}");
    }

    // Read-only mappings support atomic load but not RMW/CAS.
    assert_eq!(
        bus.atomic_load(0x2000, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect("atomic load ro"),
        0
    );
    for error in [
        bus.atomic_rmw(
            0x2000,
            MemAccessSize::U32,
            AtomicOp::Add,
            1,
            0,
            SecurityWorld::Normal,
        )
        .expect_err("atomic rmw on ro"),
        bus.atomic_cas(0x2000, MemAccessSize::U32, 0, 1, 0, SecurityWorld::Normal)
            .expect_err("atomic cas on ro"),
    ] {
        assert!(matches!(error, RhetError::PermissionDenied(_)), "{error}");
    }

    assert_eq!(
        bus.atomic_rmw(
            0x3000,
            MemAccessSize::U32,
            AtomicOp::Add,
            5,
            0,
            SecurityWorld::Normal
        )
        .expect("atomic rmw rw"),
        0
    );
    assert_eq!(
        bus.read(0x3000, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect("read rw"),
        5
    );
}

#[test]
fn map_enforces_strict_overlap_and_shadow_allows_alias() {
    let mut bus = MemBus::new("strict");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map first");
    let error = bus
        .map(
            Arc::new(TestRam::new(0x10f0, 0x100)) as Arc<dyn MemTarget>,
            0x10f0,
            MemAttrs::rw(),
            None,
        )
        .expect_err("overlapping strict mapping");
    assert!(
        matches!(error, RhetError::AddressOverlap(0x10f0, 0x11f0)),
        "{error}"
    );
    bus.map(
        Arc::new(TestRam::new(0x1100, 0x100)) as Arc<dyn MemTarget>,
        0x1100,
        MemAttrs::rw(),
        None,
    )
    .expect("adjacent mapping");

    // Shadow policy lets a later mapping take priority.
    let mut shadow = MemBus::with_overlap_policy("shadow", OverlapPolicy::Shadow);
    shadow
        .map(
            Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
            0x1000,
            MemAttrs::rw(),
            None,
        )
        .expect("shadow map first");
    shadow
        .map(
            Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
            0x1040,
            MemAttrs::rw(),
            None,
        )
        .expect("shadow map overlap");
    shadow
        .write(0x1040, MemAccessSize::U32, 7, 0, SecurityWorld::Normal)
        .expect("write shadowed");
    assert_eq!(
        shadow
            .read(0x1040, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect("read shadowed"),
        7
    );
}

#[test]
fn dynamic_map_overlap_check_is_atomic() {
    let bus = Arc::new(MemBus::new("dynamic-race"));
    let ram = Arc::new(TestRam::new(0, 0x1000)) as Arc<dyn MemTarget>;
    let successes = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let bus = Arc::clone(&bus);
                let ram = Arc::clone(&ram);
                scope.spawn(move || bus.map_dynamic(ram, 0x4000, MemAttrs::rw(), None).is_ok())
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("join") as u32)
            .sum::<u32>()
    });
    assert_eq!(successes, 1, "only one concurrent dynamic map may win");
}

#[test]
fn u128_accesses_are_rejected_by_mem_bus() {
    let mut bus = MemBus::new("u128");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map");
    let results: [RhetResult<()>; 5] = [
        bus.read(0x1000, MemAccessSize::U128, 0, SecurityWorld::Normal)
            .map(|_| ()),
        bus.write(0x1000, MemAccessSize::U128, 0, 0, SecurityWorld::Normal),
        bus.atomic_load(0x1000, MemAccessSize::U128, 0, SecurityWorld::Normal)
            .map(|_| ()),
        bus.atomic_rmw(
            0x1000,
            MemAccessSize::U128,
            AtomicOp::Add,
            1,
            0,
            SecurityWorld::Normal,
        )
        .map(|_| ()),
        bus.atomic_cas(0x1000, MemAccessSize::U128, 0, 1, 0, SecurityWorld::Normal)
            .map(|_| ()),
    ];
    for result in results {
        let error = result.expect_err("u128 must be rejected");
        assert!(matches!(error, RhetError::InvalidAccessSize(16)), "{error}");
    }
}

struct ChunkGuardRam {
    base: u64,
    data: RwLock<Vec<u8>>,
    read_chunks: Mutex<Vec<usize>>,
    write_chunks: Mutex<Vec<usize>>,
}

impl ChunkGuardRam {
    fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            data: RwLock::new(vec![0u8; size]),
            read_chunks: Mutex::new(Vec::new()),
            write_chunks: Mutex::new(Vec::new()),
        }
    }
}

impl MemTarget for ChunkGuardRam {
    fn target_id(&self) -> u32 {
        2
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.data.read().expect("chunk ram").len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().expect("chunk ram");
        let start = offset as usize;
        let mut value = 0u64;
        for index in 0..size as usize {
            value |= u64::from(data[start + index]) << (index * 8);
        }
        Ok(value & access_mask(size))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        let mut data = self.data.write().expect("chunk ram");
        let start = offset as usize;
        for index in 0..size as usize {
            data[start + index] = (val >> (index * 8)) as u8;
        }
        Ok(())
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        assert!(buf.len() <= DMA_CHUNK_BYTES, "read chunk too large");
        self.read_chunks.lock().expect("chunks").push(buf.len());
        let data = self.data.read().expect("chunk ram");
        let start = offset as usize;
        buf.copy_from_slice(&data[start..start + buf.len()]);
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        assert!(buf.len() <= DMA_CHUNK_BYTES, "write chunk too large");
        self.write_chunks.lock().expect("chunks").push(buf.len());
        let mut data = self.data.write().expect("chunk ram");
        let start = offset as usize;
        data[start..start + buf.len()].copy_from_slice(buf);
        Ok(())
    }
}

#[test]
fn byte_ranges_above_dma_limit_are_rejected_without_touching_target() {
    let ram = Arc::new(ChunkGuardRam::new(0x1000, 8));
    let mut bus = MemBus::new("dma-cap");
    bus.map(
        Arc::clone(&ram) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map ram");
    let oversized = MAX_DMA_BYTES + 1;
    assert!(matches!(
        bus.read_bytes(0x1000, oversized, 0, SecurityWorld::Normal),
        Err(RhetError::InvalidConfig(_))
    ));
    assert!(matches!(
        bus.validate_bytes(
            0x1000,
            oversized,
            MemAccessKind::Read,
            0,
            SecurityWorld::Normal
        ),
        Err(RhetError::InvalidConfig(_))
    ));
    let payload = vec![0xAAu8; oversized];
    assert!(matches!(
        bus.write_bytes(0x1000, &payload, 0, SecurityWorld::Normal),
        Err(RhetError::InvalidConfig(_))
    ));
    assert!(ram.read_chunks.lock().expect("chunks").is_empty());
    assert!(ram.write_chunks.lock().expect("chunks").is_empty());
    assert_eq!(
        bus.read_bytes(0x1000, 8, 0, SecurityWorld::Normal)
            .expect("small read still works"),
        vec![0u8; 8]
    );
}

#[test]
fn byte_ranges_are_chunked_and_cross_mapping_boundaries() {
    let first_len = 600 * 1024usize;
    let second_len = 2 * 1024 * 1024usize;
    let request_len = first_len + second_len - 256 * 1024;
    let first = Arc::new(ChunkGuardRam::new(0x2000, first_len));
    let second = Arc::new(ChunkGuardRam::new((0x2000 + first_len) as u64, second_len));
    let mut bus = MemBus::new("dma-chunks");
    bus.map(
        Arc::clone(&first) as Arc<dyn MemTarget>,
        0x2000,
        MemAttrs::rw(),
        None,
    )
    .expect("map first");
    bus.map(
        Arc::clone(&second) as Arc<dyn MemTarget>,
        (0x2000 + first_len) as u64,
        MemAttrs::rw(),
        None,
    )
    .expect("map second");

    let payload: Vec<u8> = (0..request_len).map(|index| (index % 251) as u8).collect();
    bus.write_bytes(0x2000, &payload, 0, SecurityWorld::Normal)
        .expect("chunked write across boundary");
    let actual = bus
        .read_bytes(0x2000, request_len, 0, SecurityWorld::Normal)
        .expect("chunked read across boundary");
    assert_eq!(actual, payload);

    let write_chunks = second.write_chunks.lock().expect("chunks").clone();
    assert!(
        write_chunks.contains(&DMA_CHUNK_BYTES),
        "large mapping must be split into bounded chunks: {write_chunks:?}"
    );
    assert!(write_chunks.iter().all(|len| *len <= DMA_CHUNK_BYTES));
    let read_chunks = second.read_chunks.lock().expect("chunks").clone();
    assert!(read_chunks.iter().all(|len| *len <= DMA_CHUNK_BYTES));
    assert!(first
        .write_chunks
        .lock()
        .expect("chunks")
        .iter()
        .all(|len| *len <= first_len));
}

#[test]
fn device_dma_rejects_non_dma_mappings_but_cpu_access_still_works() {
    let mut bus = MemBus::new("dma-policy");
    bus.map(
        Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map ram");
    bus.map(
        Arc::new(TestRam::new(0x2000, 0x100)) as Arc<dyn MemTarget>,
        0x2000,
        MemAttrs::rw().without_dma(),
        None,
    )
    .expect("map device");

    // CPU/MMIO accesses to a device mapping remain valid.
    assert!(bus
        .write(0x2000, MemAccessSize::U32, 0x42, 0, SecurityWorld::Normal)
        .is_ok());
    assert_eq!(
        bus.read(0x2000, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .expect("cpu read"),
        0x42
    );

    // Every DMA path refuses the device mapping before touching the target.
    let error = bus
        .read_bytes(0x2000, 4, 0, SecurityWorld::Normal)
        .expect_err("bulk DMA read must fail");
    assert!(matches!(error, RhetError::PermissionDenied(_)), "{error}");
    let error = bus
        .write_bytes(0x2000, &[1, 2, 3, 4], 0, SecurityWorld::Normal)
        .expect_err("bulk DMA write must fail");
    assert!(matches!(error, RhetError::PermissionDenied(_)), "{error}");
    assert!(matches!(
        bus.dma_read(0x2000, MemAccessSize::U32, 0, SecurityWorld::Normal),
        Err(RhetError::PermissionDenied(_))
    ));
    assert!(matches!(
        bus.dma_write(0x2000, MemAccessSize::U32, 1, 0, SecurityWorld::Normal),
        Err(RhetError::PermissionDenied(_))
    ));
    assert!(matches!(
        bus.validate_bytes(0x2000, 4, MemAccessKind::Write, 0, SecurityWorld::Normal),
        Err(RhetError::PermissionDenied(_))
    ));

    // Normal RAM mappings remain DMA-accessible.
    bus.dma_write(0x1000, MemAccessSize::U32, 7, 0, SecurityWorld::Normal)
        .expect("ram dma write");
    assert_eq!(
        bus.read_bytes(0x1000, 4, 0, SecurityWorld::Normal)
            .expect("ram dma read")
            .as_slice(),
        &7u32.to_le_bytes()
    );
}
