use rhetsim_core::mem::MemTarget;
use rhetsim_kit::host::{ExitKind, ExitRequest, ShutdownSink};
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::unit::UnitExt;
use rhetsim_kit::ComponentRole;
use rhetsim_misc_sifive_test::*;
use std::sync::Arc;

fn request(kind: ExitKind) -> ExitRequest {
    ExitRequest { kind, code: None }
}

#[test]
fn decodes_finisher_values() {
    for (value, expected) in [
        (FINISHER_PASS, request(ExitKind::PowerOff)),
        (FINISHER_FAIL, request(ExitKind::Failure)),
        (FINISHER_RESET, request(ExitKind::Reset)),
    ] {
        let test = SiFiveTest::new();
        test.write(0, MemAccessSize::U32, value as u64).unwrap();
        assert_eq!(test.request(), Some(expected));
        assert_eq!(test.take_exit_request(), Some(expected));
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
    assert_eq!(test.take_exit_request(), Some(request(ExitKind::Reset)));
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
fn unit_exposes_shutdown_sink_and_class_role() {
    let unit = SiFiveTestUnit::new("test0", Arc::new(SiFiveTest::new()));
    let sink: Arc<dyn ShutdownSink> = unit
        .capability_owned::<rhetsim_kit::unit::ShutdownSinkCapability>()
        .expect("shutdown sink");
    unit.inner()
        .write(0, MemAccessSize::U32, FINISHER_RESET as u64)
        .unwrap();
    assert_eq!(sink.take_exit_request(), Some(request(ExitKind::Reset)));
    assert_eq!(unit.inner().request(), None);

    let class = sifive_test_class().expect("finisher class");
    assert!(class.roles.contains(&ComponentRole::MmioDevice));
    assert!(class.roles.contains(&ComponentRole::SystemDescriber));
    assert!(class.roles.contains(&ComponentRole::ShutdownSink));
}

#[test]
fn reads_as_zero() {
    let test = SiFiveTest::new();
    assert_eq!(test.read(0, MemAccessSize::U32).unwrap(), 0);
    assert_eq!(test.size(), SIFIVE_TEST_SIZE);
}

#[test]
fn class_typed_config_rejects_unknown_fields() {
    let class = sifive_test_class().unwrap();
    assert!(class
        .validate_config_value(&serde_json::json!({"base": 0x100000}))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"bass": 0x100000}))
        .is_err());
}
