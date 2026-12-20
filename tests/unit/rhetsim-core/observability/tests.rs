use rhetsim_core::checker::Checker;
use rhetsim_core::checker::{CheckerMode, MemChecker};
use rhetsim_core::error::OmniError;
use rhetsim_core::metrics::sample;
use rhetsim_core::metrics::MetricSample;
use rhetsim_core::metrics::MetricsSource;
use rhetsim_core::observability::*;
use std::sync::Arc;

#[test]
fn declarations_mark_interfaces_partial() {
    let declarations = observability_declarations();
    assert_eq!(declarations.len(), 3);
    for name in ["PMU", "RAS", "error_injection"] {
        let declaration = declarations
            .iter()
            .find(|declaration| declaration.name == name)
            .unwrap_or_else(|| panic!("missing {name} declaration"));
        assert_eq!(declaration.support, ObservabilitySupport::Partial);
        assert_eq!(declaration.marker, "◐");
        assert!(declaration.note.contains("test double"));
        assert!(declaration.note.contains("not a"));
    }
}

#[test]
fn pmu_test_double_counts_enabled_events_on_metrics_face() {
    let pmu = TestPmu::default();
    assert_eq!(pmu.events().len(), 2);
    pmu.record(0, 7).expect("record cycles");
    pmu.record(1, 3).expect("record instret");
    assert_eq!(pmu.counter(0), Some(7));
    let samples = pmu.sample();
    assert_eq!(sample(&samples, "cycles"), Some(7));
    assert_eq!(sample(&samples, "instret"), Some(3));
    assert_eq!(MetricsSource::metric_descs(&pmu).len(), 2);
    assert_eq!(MetricsSource::sample_metrics(&pmu), samples);

    pmu.disable(0).expect("disable cycles");
    assert_eq!(pmu.is_enabled(0), Some(false));
    pmu.record(0, 100).expect("record disabled cycles");
    assert_eq!(pmu.counter(0), Some(7));
    let samples = pmu.sample();
    assert_eq!(sample(&samples, "cycles"), None);
    assert_eq!(sample(&samples, "instret"), Some(3));
    assert!(pmu.record(99, 1).is_err());
    pmu.reset();
    assert_eq!(
        pmu.sample(),
        vec![MetricSample {
            name: "instret",
            value: 0
        }]
    );
    assert_eq!(pmu.counter(1).unwrap_or(0), 0);
}

#[test]
fn ras_test_double_records_and_clears_events() {
    let ras = TestRas::new();
    ras.report(RasEvent::new(
        "npu0",
        "ecc_corrected",
        RasSeverity::Corrected,
        "recovered",
    ))
    .expect("report corrected event");
    ras.report(RasEvent {
        source: "npu0".to_string(),
        kind: "ecc_uncorrected",
        severity: RasSeverity::Uncorrected,
        address: Some(0x1000),
        detail: "poisoned line".to_string(),
    })
    .expect("report uncorrected event");
    assert_eq!(ras.count(), 2);
    let events = ras.events();
    assert_eq!(events[0].severity.name(), "corrected");
    assert_eq!(events[1].address, Some(0x1000));
    ras.clear();
    assert!(ras.events().is_empty());
}

#[test]
fn error_injector_test_double_feeds_checker_and_ras() {
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    let ras = Arc::new(TestRas::new());
    let injector = TestErrorInjector::with_checker_and_ras(
        Arc::clone(&checker) as Arc<dyn Checker>,
        Arc::clone(&ras) as Arc<dyn Ras>,
    );
    let mut injection = ErrorInjection::new("npu0", "injected_ecc", 0x2000);
    injection.count = 2;
    injection.detail = "double-bit error".to_string();
    injector.inject(injection).expect("inject error");
    assert_eq!(injector.count(), 1);
    assert_eq!(injector.injections().len(), 1);
    assert_eq!(checker.violations().len(), 2);
    assert_eq!(checker.violations()[0].rule, "injected_ecc");
    assert_eq!(ras.count(), 1);
    assert_eq!(ras.events()[0].address, Some(0x2000));

    let failing = Arc::new(MemChecker::new(CheckerMode::Fail));
    let injector = TestErrorInjector::with_checker(failing);
    let error = injector
        .inject(ErrorInjection::new("npu0", "injected_fault", 0x3000))
        .expect_err("fail-mode checker must reject injected error");
    assert!(matches!(error, OmniError::CheckerViolation(_)));
    assert_eq!(injector.count(), 1);
    assert!(injector.inject(ErrorInjection::new("", "bad", 0)).is_err());
    injector.clear();
    assert_eq!(injector.count(), 0);
}
