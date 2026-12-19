use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_misc_sifive_test::*;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[test]
fn decodes_finisher_values() {
    for (value, expected) in [
        (FINISHER_PASS, ResetRequest::PowerOff),
        (FINISHER_FAIL, ResetRequest::Failure),
        (FINISHER_RESET, ResetRequest::Reset),
    ] {
        let test = SiFiveTest::new();
        test.write(0, MemAccessSize::U32, value as u64).unwrap();
        assert_eq!(test.request(), Some(expected));
        assert_eq!(test.take_request(), Some(expected));
        assert_eq!(test.request(), None);
    }
}

#[test]
fn keeps_the_first_request() {
    let test = SiFiveTest::new();
    test.write(0, MemAccessSize::U32, FINISHER_RESET as u64)
        .unwrap();
    test.write(0, MemAccessSize::U32, FINISHER_PASS as u64)
        .unwrap();
    assert_eq!(test.take_request(), Some(ResetRequest::Reset));
}

#[test]
fn ignores_unknown_and_offset_writes() {
    let test = SiFiveTest::new();
    test.write(0, MemAccessSize::U32, 0x1234).unwrap();
    test.write(4, MemAccessSize::U32, FINISHER_PASS as u64)
        .unwrap();
    assert_eq!(test.request(), None);
}

#[test]
fn raises_the_stop_flag() {
    let stop = Arc::new(AtomicBool::new(false));
    let test = SiFiveTest::with_stop(stop.clone());
    test.write(0, MemAccessSize::U32, FINISHER_PASS as u64)
        .unwrap();
    assert!(stop.load(Ordering::Acquire));
}

#[test]
fn reads_as_zero() {
    let test = SiFiveTest::new();
    assert_eq!(test.read(0, MemAccessSize::U32).unwrap(), 0);
    assert_eq!(test.size(), SIFIVE_TEST_SIZE);
}
