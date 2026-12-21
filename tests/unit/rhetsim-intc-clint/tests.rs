use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::unit::Unit;
use rhetsim_intc_clint::*;
use rhetsim_kit::mem::MemAccessSize;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[test]
fn test_mtime_tick() {
    let clint = Clint::new("clint0", 1, 0x200_0000);
    assert_eq!(clint.mtime(), 0);
    clint.tick(100);
    assert_eq!(clint.mtime(), 100);
    clint.tick(50);
    assert_eq!(clint.mtime(), 150);
}

#[test]
fn test_mtime_read_write() {
    let clint = Clint::new("clint0", 1, 0x200_0000);
    clint
        .write(MTIME_OFFSET, MemAccessSize::U64, 0x12345678_ABCDEF00)
        .unwrap();
    let val = clint.read(MTIME_OFFSET, MemAccessSize::U64).unwrap();
    assert_eq!(val, 0x12345678_ABCDEF00);
}

#[test]
fn test_mtimecmp_timer_pending() {
    let clint = Clint::new("clint0", 2, 0x200_0000);
    assert!(!clint.timer_pending(0));

    clint.write(MTIMECMP_BASE, MemAccessSize::U64, 100).unwrap();
    assert!(!clint.timer_pending(0));

    clint.tick(100);
    assert!(clint.timer_pending(0));
    assert!(!clint.timer_pending(1));
}

#[test]
fn test_msip() {
    let clint = Clint::new("clint0", 2, 0x200_0000);
    assert!(!clint.sw_pending(0));

    clint.write(MSIP_BASE, MemAccessSize::U32, 1).unwrap();
    assert!(clint.sw_pending(0));
    assert!(!clint.sw_pending(1));

    clint.write(MSIP_BASE + 4, MemAccessSize::U32, 1).unwrap();
    assert!(clint.sw_pending(1));

    clint.write(MSIP_BASE, MemAccessSize::U32, 0).unwrap();
    assert!(!clint.sw_pending(0));
}

#[test]
fn test_irq_sink() {
    let clint = Clint::new("clint0", 2, 0x200_0000);
    clint.raise(0).unwrap();
    assert!(clint.sw_pending(0));
    clint.lower(0).unwrap();
    assert!(!clint.sw_pending(0));
}

#[test]
fn test_reset() {
    let mut clint = Clint::new("clint0", 1, 0x200_0000);
    clint.tick(500);
    clint.write(MSIP_BASE, MemAccessSize::U32, 1).unwrap();
    clint.write(MTIMECMP_BASE, MemAccessSize::U64, 42).unwrap();

    clint.reset().unwrap();
    assert_eq!(clint.mtime(), 0);
    assert!(!clint.sw_pending(0));
    assert!(!clint.timer_pending(0));
}

#[test]
fn test_partial_access() {
    let clint = Clint::new("clint0", 1, 0x200_0000);
    clint
        .write(MTIME_OFFSET, MemAccessSize::U32, 0xDEADBEEF)
        .unwrap();
    let lo = clint.read(MTIME_OFFSET, MemAccessSize::U32).unwrap();
    assert_eq!(lo, 0xDEADBEEF);

    clint
        .write(MTIME_OFFSET + 4, MemAccessSize::U32, 0xCAFEBABE)
        .unwrap();
    let full = clint.read(MTIME_OFFSET, MemAccessSize::U64).unwrap();
    assert_eq!(full, 0xCAFEBABE_DEADBEEF);
}

#[test]
fn test_supervisor_timer_window() {
    let clint = Clint::new("clint0", 2, 0);
    assert!(!clint.stimer_pending(0));

    clint.write(STIMECMP_BASE, MemAccessSize::U64, 100).unwrap();
    assert!(!clint.stimer_pending(0));

    clint.tick(100);
    assert!(clint.stimer_pending(0));
    assert!(!clint.stimer_pending(1));

    let lo = clint.read(STIMECMP_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(lo, 100);
    let hi = clint.read(STIMECMP_BASE + 4, MemAccessSize::U32).unwrap();
    assert_eq!(hi, 0);
}

#[test]
fn test_supervisor_soft_window() {
    let clint = Clint::new("clint0", 2, 0);
    assert!(!clint.ssoft_pending(0));

    clint.write(SSIP_BASE, MemAccessSize::U32, 1).unwrap();
    assert!(clint.ssoft_pending(0));
    assert!(!clint.ssoft_pending(1));

    clint.write(SSIP_BASE, MemAccessSize::U32, 0).unwrap();
    assert!(!clint.ssoft_pending(0));
}

#[test]
fn test_local_core_view_routes_supervisor_windows() {
    let clint = Clint::new("clint0", 2, 0);
    clint.set_local_core_view(true);

    // Initiator 1 sees its own local hart 0: the stimecmp/sip windows are
    // routed to model hart 1, leaving hart 0 untouched.
    clint
        .write_from(STIMECMP_BASE, MemAccessSize::U64, 0x1000, 1)
        .unwrap();
    assert_eq!(
        clint
            .read_from(STIMECMP_BASE + 8, MemAccessSize::U64, 0)
            .unwrap(),
        0x1000
    );
    assert_eq!(
        clint
            .read_from(STIMECMP_BASE, MemAccessSize::U64, 0)
            .unwrap(),
        u64::MAX
    );

    clint
        .write_from(SSIP_BASE, MemAccessSize::U32, 1, 1)
        .unwrap();
    assert!(clint.ssoft_pending(1));
    assert!(!clint.ssoft_pending(0));
}

#[test]
fn test_shared_clock_is_mtime() {
    let clint = Clint::new("clint0", 1, 0x200_0000);
    let clock = clint.shared_clock();
    clock.fetch_add(7, Ordering::Relaxed);
    assert_eq!(clint.mtime(), 7);
    clint.tick(3);
    assert_eq!(clock.load(Ordering::Relaxed), 10);
}

#[test]
fn test_wake_hook_fires_on_state_changes() {
    use std::sync::atomic::AtomicUsize;

    let clint = Clint::new("clint0", 1, 0x200_0000);
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    clint.set_wake_hook(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    })));
    clint.write(MSIP_BASE, MemAccessSize::U32, 1).unwrap();
    clint.write(MTIMECMP_BASE, MemAccessSize::U64, 10).unwrap();
    clint.write(MTIME_OFFSET, MemAccessSize::U64, 1).unwrap();
    clint.raise(0).unwrap();
    assert!(count.load(Ordering::Relaxed) >= 4);
    clint.set_wake_hook(None);
}

#[test]
fn test_concurrent_partial_mtime_writes() {
    use std::thread;

    let clint = Arc::new(Clint::new("clint0", 1, 0x200_0000));
    let mut handles = Vec::new();
    for i in 0..8u64 {
        let clint = Arc::clone(&clint);
        handles.push(thread::spawn(move || {
            clint
                .write(MTIME_OFFSET + i, MemAccessSize::U8, 0x10 + i)
                .unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let val = clint.read(MTIME_OFFSET, MemAccessSize::U64).unwrap();
    for i in 0..8u64 {
        assert_eq!((val >> (i * 8)) & 0xFF, 0x10 + i);
    }
}

#[test]
fn msip_and_ssip_respect_byte_lanes_and_width() {
    let clint = Clint::new("clint0", 2, 0x200_0000);

    // A non-bit byte lane must not set MSIP bit 0.
    clint.write(MSIP_BASE + 1, MemAccessSize::U8, 1).unwrap();
    assert!(!clint.sw_pending(0));
    clint.write(MSIP_BASE, MemAccessSize::U8, 1).unwrap();
    assert!(clint.sw_pending(0));
    assert_eq!(clint.read(MSIP_BASE, MemAccessSize::U8).unwrap(), 1);
    assert_eq!(clint.read(MSIP_BASE + 1, MemAccessSize::U8).unwrap(), 0);
    clint.write(MSIP_BASE + 1, MemAccessSize::U8, 0xFF).unwrap();
    assert!(clint.sw_pending(0));
    clint.write(MSIP_BASE, MemAccessSize::U32, 0).unwrap();
    assert!(!clint.sw_pending(0));
    clint.write(MSIP_BASE, MemAccessSize::U16, 1).unwrap();
    assert!(clint.sw_pending(0));

    // Hart 1 is isolated and the supervisor software window shares the rules.
    clint.write(MSIP_BASE + 4, MemAccessSize::U8, 1).unwrap();
    assert!(clint.sw_pending(1));
    assert!(clint.sw_pending(0));
    clint.write(SSIP_BASE + 2, MemAccessSize::U8, 1).unwrap();
    assert!(!clint.ssoft_pending(0));
    clint.write(SSIP_BASE, MemAccessSize::U8, 1).unwrap();
    assert!(clint.ssoft_pending(0));
    clint.write(SSIP_BASE + 1, MemAccessSize::U8, 0xFF).unwrap();
    assert!(clint.ssoft_pending(0));
    clint.write(SSIP_BASE, MemAccessSize::U8, 0).unwrap();
    assert!(!clint.ssoft_pending(0));
}

#[test]
fn clint_validates_configuration_without_assertions() {
    assert!(Clint::try_new("clint0", 0, 0x200_0000).is_err());
    assert!(Clint::try_new("clint0", 1025, 0x200_0000).is_err());
    assert!(Clint::try_new("clint0", 1024, 0x200_0000).is_ok());
    assert!(Clint::try_new("clint0", 1, u64::MAX - 8).is_err());
    assert!(Clint::try_new("clint0", 1, 0x200_0000).is_ok());

    let clint = Clint::new("clint0", 0, 0);
    assert_eq!(clint.num_harts(), 1);
    let clint = Clint::new("clint0", usize::MAX, 0);
    assert_eq!(clint.num_harts(), 1024);
}

#[test]
fn supervisor_windows_cover_every_hart_up_to_the_limit() {
    let clint = Clint::new("clint0", 1024, 0);
    // The last SSIP slot sits immediately before STIMECMP_BASE.
    clint
        .write(SSIP_BASE + 4 * 1023, MemAccessSize::U32, 1)
        .unwrap();
    assert!(clint.ssoft_pending(1023));
    // Programming stimecmp for the last hart does not alias SSIP.
    clint
        .write(STIMECMP_BASE + 8 * 1023, MemAccessSize::U64, 42)
        .unwrap();
    assert_eq!(clint.stimecmp(1023), 42);
    assert!(clint.ssoft_pending(1023));
    assert!(
        clint
            .read(SSIP_BASE + 4 * 1023, MemAccessSize::U32)
            .unwrap()
            & 1
            == 1
    );
}

#[test]
fn clint_typed_config_rejects_typos_and_bad_ranges() {
    let class = rhetsim_intc_clint::clint_class().expect("CLINT class");
    assert!(class
        .validate_config_value(&serde_json::json!({
            "num_harts": 2,
            "base": 0x0200_0000u64,
            "local_core_view": true
        }))
        .is_ok());
    assert!(class.validate_config_value(&serde_json::json!({})).is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_hart": 2}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_harts": "two"}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_harts": 0}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_harts": 1025}))
        .is_err());
}
