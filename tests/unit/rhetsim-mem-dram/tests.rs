use rhetsim_kit::backend::transaction::Request;
use rhetsim_kit::backend::transaction::RequestOp;
use rhetsim_kit::backend::TransactionEngine;
use rhetsim_kit::mem::AtomicOp;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::MemoryTiming;
use rhetsim_kit::prelude::MemTarget;
use rhetsim_kit::prelude::Unit;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_mem_dram::*;
use std::sync::Arc;

#[test]
fn test_dram_read_write_u32() {
    let dram = Dram::new("test-dram", 4096);
    dram.write(0, MemAccessSize::U32, 0xDEADBEEF).unwrap();
    let val = dram.read(0, MemAccessSize::U32).unwrap();
    assert_eq!(val, 0xDEADBEEF);
}

#[test]
fn test_dram_read_write_u8() {
    let dram = Dram::new("test-dram", 4096);
    dram.write(10, MemAccessSize::U8, 0x42).unwrap();
    assert_eq!(dram.read(10, MemAccessSize::U8).unwrap(), 0x42);
}

#[test]
fn test_dram_read_write_u64() {
    let dram = Dram::new("test-dram", 4096);
    dram.write(8, MemAccessSize::U64, 0x0123456789ABCDEF)
        .unwrap();
    assert_eq!(
        dram.read(8, MemAccessSize::U64).unwrap(),
        0x0123456789ABCDEF
    );
}

#[test]
fn test_dram_bulk() {
    let dram = Dram::new("test-dram", 4096);
    let src = b"Hello, DRAM!";
    dram.write_bulk(100, src).unwrap();
    let mut dst = vec![0u8; src.len()];
    dram.read_bulk(100, &mut dst).unwrap();
    assert_eq!(&dst, src);
}

#[test]
fn test_dram_out_of_bounds() {
    let dram = Dram::new("test-dram", 16);
    assert!(dram.write(15, MemAccessSize::U32, 0).is_err());
    assert!(dram.read(15, MemAccessSize::U32).is_err());
}

#[test]
fn test_dram_reset() {
    let mut dram = Dram::new("test-dram", 4096);
    dram.write(0, MemAccessSize::U32, 0xDEADBEEF).unwrap();
    dram.reset().unwrap();
    assert_eq!(dram.read(0, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn test_dram_with_base() {
    let dram = Dram::with_base("test-dram", 4096, 0x8000_0000);
    assert_eq!(dram.base(), 0x8000_0000);
    assert_eq!(dram.size(), 4096);
}

#[test]
fn test_atomic_rmw_add_concurrent() {
    use std::sync::Arc;
    use std::thread;

    let dram = Arc::new(Dram::new("test-dram", 64));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let dram = Arc::clone(&dram);
        handles.push(thread::spawn(move || {
            for _ in 0..10_000 {
                dram.atomic_rmw(0, MemAccessSize::U64, AtomicOp::Add, 1)
                    .unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(dram.read(0, MemAccessSize::U64).unwrap(), 40_000);
}

#[test]
fn test_atomic_cas_and_signed_min_max() {
    let dram = Dram::new("test-dram", 64);
    dram.write(0, MemAccessSize::U32, 5).unwrap();
    assert_eq!(dram.atomic_cas(0, MemAccessSize::U32, 5, 9).unwrap(), 5);
    assert_eq!(dram.read(0, MemAccessSize::U32).unwrap(), 9);
    assert_eq!(dram.atomic_cas(0, MemAccessSize::U32, 5, 1).unwrap(), 9);
    assert_eq!(dram.read(0, MemAccessSize::U32).unwrap(), 9);

    // 0xFFFF_FFFF is -1 for signed min/max on a 32-bit access.
    dram.write(0, MemAccessSize::U32, 0xFFFF_FFFF).unwrap();
    let old = dram
        .atomic_rmw(0, MemAccessSize::U32, AtomicOp::Min, 3)
        .unwrap();
    assert_eq!(old, 0xFFFF_FFFF);
    assert_eq!(dram.read(0, MemAccessSize::U32).unwrap(), 0xFFFF_FFFF);

    let old = dram
        .atomic_rmw(0, MemAccessSize::U32, AtomicOp::MinU, 3)
        .unwrap();
    assert_eq!(old, 0xFFFF_FFFF);
    assert_eq!(dram.read(0, MemAccessSize::U32).unwrap(), 3);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_memory_timing_service_model() {
    let timing = MemoryTiming::new(80, 25, 16);
    assert_eq!(timing.service_ns(0, 0), 80);
    assert_eq!(timing.service_ns(25, 0), 81);
    assert_eq!(timing.service_ns(0, 15), 80);
    assert_eq!(timing.service_ns(0, 16), 160);
    assert_eq!(timing.service_ns(0, 32), 240);
    assert_eq!(timing.bandwidth_bytes_per_ns(), 25);
}

#[test]
fn functional_and_timed_dram_agree_on_work_units() {
    let dram = Arc::new(Dram::with_base("dram", 0x1000, 0));
    dram.write(0, MemAccessSize::U64, 0x1122_3344_5566_7788)
        .unwrap();
    let functional = dram.read(0, MemAccessSize::U64).unwrap();
    assert_eq!(functional, 0x1122_3344_5566_7788);

    let engine = DramTransaction::new(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        MemoryTiming::new(80, 25, 16),
    );
    let timed = engine
        .submit(
            Request::new(RequestOp::MemRead {
                addr: 0,
                size: MemAccessSize::U64,
                initiator: 0,
                world: SecurityWorld::Normal,
            })
            .at(0),
        )
        .expect("timed read");
    assert_eq!(timed.value, functional);
    assert_eq!(timed.work_units, 8, "same bytes as the functional path");
    assert!(timed.duration_ns > 0, "timed model reports service time");
}

#[test]
fn test_dram_transaction_reports_latency_and_queueing() {
    let dram = Arc::new(Dram::with_base("dram", 0x1000, 0x1000));
    let engine = DramTransaction::new(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        MemoryTiming::new(100, 10, 4),
    );

    let write = engine
        .submit(
            Request::new(RequestOp::MemWrite {
                addr: 0x1000,
                size: MemAccessSize::U32,
                value: 0xDEAD_BEEF,
                initiator: 0,
                world: SecurityWorld::Normal,
            })
            .at(1000),
        )
        .expect("timed write");
    assert!(write.is_ok());
    assert_eq!(write.duration_ns, 100);
    assert_eq!(write.time_ns, 1100);
    assert_eq!(write.work_units, 4);

    let read = engine
        .submit(
            Request::new(RequestOp::MemRead {
                addr: 0x1000,
                size: MemAccessSize::U32,
                initiator: 0,
                world: SecurityWorld::Normal,
            })
            .at(2000),
        )
        .expect("timed read");
    assert_eq!(read.value, 0xDEAD_BEEF);
    assert_eq!(read.duration_ns, 100);

    for value in 0u64..5 {
        engine
            .submit_async(Request::new(RequestOp::MemWrite {
                addr: 0x1000,
                size: MemAccessSize::U32,
                value,
                initiator: 0,
                world: SecurityWorld::Normal,
            }))
            .expect("queued write");
    }
    let mut durations = Vec::new();
    while let Some(completion) = engine.poll_completion() {
        durations.push(completion.duration_ns);
    }
    assert_eq!(durations, vec![100, 100, 100, 100, 200]);
}

#[test]
fn test_mttcg_raw_access_and_atomics() {
    use std::thread;

    let dram = Arc::new(Dram::new("test-dram", 4096));
    dram.write_bulk(0, b"hello").unwrap();
    let dm = dram
        .enable_mttcg_raw()
        .expect("raw mode needs an aligned buffer");
    assert_eq!(dm.size(), 4096);
    dram.write(8, MemAccessSize::U64, 5).unwrap();
    assert_eq!(dram.read(8, MemAccessSize::U64).unwrap(), 5);

    let mut handles = Vec::new();
    for _ in 0..4 {
        let dram = Arc::clone(&dram);
        handles.push(thread::spawn(move || {
            for _ in 0..10_000 {
                dram.atomic_rmw(8, MemAccessSize::U64, AtomicOp::Add, 1)
                    .unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(dram.read(8, MemAccessSize::U64).unwrap(), 40_005);

    let old = dram.atomic_cas(8, MemAccessSize::U64, 40_005, 7).unwrap();
    assert_eq!(old, 40_005);
    assert_eq!(dram.read(8, MemAccessSize::U64).unwrap(), 7);

    let mut buf = [0u8; 5];
    dram.read_bulk(0, &mut buf).unwrap();
    assert_eq!(&buf, b"hello");
}

#[test]
fn test_dram_rejects_u128_access() {
    let dram = Dram::new("test-dram", 64);
    for error in [
        dram.read(0, MemAccessSize::U128).expect_err("read u128"),
        dram.write(0, MemAccessSize::U128, 0)
            .expect_err("write u128"),
        dram.atomic_load(0, MemAccessSize::U128)
            .expect_err("atomic load u128"),
        dram.atomic_rmw(0, MemAccessSize::U128, AtomicOp::Add, 1)
            .expect_err("atomic rmw u128"),
        dram.atomic_cas(0, MemAccessSize::U128, 0, 1)
            .expect_err("atomic cas u128"),
    ] {
        assert!(
            matches!(error, rhetsim_core::error::RhetError::InvalidAccessSize(16)),
            "{error}"
        );
    }
}

#[test]
fn checked_bounds_reject_large_offsets_without_panicking() {
    let dram = Dram::with_base("test-dram", 64, 0x8000_0000);
    for offset in [
        u64::MAX,
        u64::MAX - 3,
        u64::MAX - 7,
        0xffff_ffff_ffff_fff0,
        1 << 63,
    ] {
        assert!(dram.read(offset, MemAccessSize::U64).is_err());
        assert!(dram.write(offset, MemAccessSize::U64, 1).is_err());
        assert!(dram.atomic_load(offset, MemAccessSize::U32).is_err());
        assert!(dram
            .atomic_rmw(offset, MemAccessSize::U32, AtomicOp::Add, 1)
            .is_err());
        assert!(dram.atomic_cas(offset, MemAccessSize::U32, 0, 1).is_err());
        let mut buf = [0u8; 8];
        assert!(dram.read_bulk(offset, &mut buf).is_err());
        assert!(dram.write_bulk(offset, &buf).is_err());
    }
    // An error address computed from base + offset must not overflow.
    let high = Dram::with_base("high-dram", 64, u64::MAX - 8);
    assert!(high.read(u64::MAX, MemAccessSize::U8).is_err());
    assert!(high.write(u64::MAX, MemAccessSize::U8, 0).is_err());
}

#[test]
fn dram_transaction_rejects_out_of_range_and_overflowing_addresses() {
    let dram = Arc::new(Dram::with_base("dram", 0x1000, 0x1000));
    let engine = DramTransaction::new(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        MemoryTiming::new(100, 10, 4),
    );
    for (addr, size) in [
        (0x1fff, MemAccessSize::U64),
        (0x2000, MemAccessSize::U8),
        (u64::MAX, MemAccessSize::U8),
        (u64::MAX - 3, MemAccessSize::U64),
        (0, MemAccessSize::U32),
    ] {
        let read = engine
            .submit(
                Request::new(RequestOp::MemRead {
                    addr,
                    size,
                    initiator: 0,
                    world: SecurityWorld::Normal,
                })
                .at(0),
            )
            .expect_err("out-of-range read must fail");
        assert!(matches!(
            read,
            rhetsim_core::error::RhetError::AddressNotMapped(_)
        ));
        let write = engine
            .submit(
                Request::new(RequestOp::MemWrite {
                    addr,
                    size,
                    value: 0,
                    initiator: 0,
                    world: SecurityWorld::Normal,
                })
                .at(0),
            )
            .expect_err("out-of-range write must fail");
        assert!(matches!(
            write,
            rhetsim_core::error::RhetError::AddressNotMapped(_)
        ));
    }
}

#[test]
fn host_info_pointer_remains_valid_across_locked_accesses() {
    let mut dram = Dram::with_base("dram", 4096, 0x8000_0000);
    let (ptr, base, size) = dram.host_info();
    assert_eq!((base, size), (0x8000_0000, 4096));
    assert!(!ptr.is_null());

    // Write through the direct pointer, observe through the locked API.
    unsafe { ptr.write(0x5A) };
    assert_eq!(dram.read(0, MemAccessSize::U8).unwrap(), 0x5A);

    // Locked writes and reset must not invalidate the published pointer.
    dram.write(8, MemAccessSize::U64, 0x1122_3344_5566_7788)
        .unwrap();
    let raw = unsafe { ptr.add(8).cast::<u64>().read_unaligned() };
    assert_eq!(raw, 0x1122_3344_5566_7788);
    dram.write_bulk(16, &[1, 2, 3, 4]).unwrap();
    assert_eq!(unsafe { *ptr.add(16) }, 1);
    dram.reset().unwrap();
    assert_eq!(unsafe { *ptr.add(8) }, 0);
    assert_eq!(unsafe { *ptr.add(16) }, 0);
}
