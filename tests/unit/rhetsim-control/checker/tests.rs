use rhetsim_control::checker::*;
use rhetsim_control::evidence::canonical_sha256;
use rhetsim_core::checker::Checker;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::checker::Violation;
use rhetsim_core::error::OmniError;
use rhetsim_core::mem::{MemAccessKind, MemAccessSize};
use serde_json::json;

fn violation(rule: &'static str, addr: u64) -> Violation {
    Violation {
        rule,
        addr,
        size: MemAccessSize::U32,
        kind: MemAccessKind::Read,
        initiator: 3,
        detail: "bad access".to_string(),
    }
}

#[test]
fn fail_mode_violation_fails_bundle() {
    let bundle =
        CheckerBundle::from_violations(CheckerMode::Fail, vec![violation("unmapped", 0x3000)]);
    assert!(bundle.failed());
    assert!(!bundle.passed());
    assert_eq!(bundle.status(), "failed");
    assert_eq!(bundle.total(), 1);
    assert_eq!(bundle.document()["mode"], json!("fail"));
    assert_eq!(bundle.document()["checked"], json!(true));
    assert_eq!(
        bundle.document()["violations"][0]["rule"],
        json!("unmapped")
    );
    assert_eq!(bundle.document()["violations"][0]["addr"], json!(0x3000));
    assert_eq!(bundle.document()["violations"][0]["size"], json!(4));
    assert_eq!(bundle.document()["violations"][0]["kind"], json!("read"));
    assert_eq!(bundle.document()["violations"][0]["initiator"], json!(3));
    assert_eq!(bundle.document()["summary"]["total"], json!(1));
    assert_eq!(
        bundle.document()["summary"]["by_rule"],
        json!([{"rule": "unmapped", "count": 1}])
    );
    let mut body = bundle.document().clone();
    let object = body.as_object_mut().unwrap();
    object.remove("digest");
    object.remove("digest_alg");
    assert_eq!(bundle.document()["digest"], json!(canonical_sha256(&body)));
}

#[test]
fn warn_records_but_passes_and_off_records_nothing() {
    let warn =
        CheckerBundle::from_violations(CheckerMode::Warn, vec![violation("misaligned", 0x1001)]);
    assert!(warn.passed());
    assert_eq!(warn.status(), "passed");
    assert_eq!(warn.total(), 1);
    assert_eq!(warn.document()["mode"], json!("warn"));

    let off = CheckerBundle::from_violations(CheckerMode::Off, vec![violation("unmapped", 0x3000)]);
    assert!(off.passed());
    assert_eq!(off.status(), "passed");
    assert_eq!(off.total(), 0);
    assert_eq!(off.document()["checked"], json!(false));
    assert_eq!(off.document()["violations"], json!([]));
    assert_eq!(off.document()["summary"]["total"], json!(0));
}

#[test]
fn cross_model_checker_reports_rules_and_gates_fail_mode() {
    use rhetsim_kit::class::ModelTolerance;
    use rhetsim_kit::conformance::{CanonicalEvent, CrossModelObservation};
    use std::collections::BTreeMap;
    let base = CrossModelObservation {
        unit: String::new(),
        model: "functional".to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: true,
        canonical_events: vec![CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1")],
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        metrics: BTreeMap::from([("jobs".to_string(), 1), ("duration".to_string(), 0)]),
        tolerances: Vec::new(),
    };
    let timed = CrossModelObservation {
        unit: String::new(),
        model: "loose".to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: true,
        canonical_events: vec![
            CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1"),
            CanonicalEvent::dma("dev", "complete job=1"),
        ],
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 2)]),
        metrics: BTreeMap::from([("jobs".to_string(), 2), ("duration".to_string(), 10)]),
        tolerances: vec![ModelTolerance::new("duration", "functional", 0, 0)],
    };
    let observations = vec![base, timed];
    let violations = cross_model_violations(&observations);
    assert_eq!(violations.len(), 3);
    let rules: Vec<&str> = violations.iter().map(|violation| violation.rule).collect();
    assert_eq!(
        rules,
        vec![
            "cross_model_canonical_event",
            "cross_model_invariant_metric",
            "cross_model_tolerance"
        ]
    );

    let warn = CrossModelChecker::new(CheckerMode::Warn);
    warn.check(&observations).expect("warn mode passes");
    let bundle = CheckerBundle::from_violations(CheckerMode::Warn, warn.violations());
    assert!(bundle.passed());
    assert_eq!(bundle.total(), 3);
    assert!(bundle
        .summary()
        .by_rule
        .iter()
        .any(|(rule, count)| rule == "cross_model_canonical_event" && *count == 1));

    let fail = CrossModelChecker::new(CheckerMode::Fail);
    let error = fail.check(&observations).expect_err("fail mode rejects");
    assert!(matches!(error, OmniError::CheckerViolation(_)), "{error}");
    let bundle = CheckerBundle::from_violations(CheckerMode::Fail, fail.violations());
    assert!(bundle.failed());

    let off = CrossModelChecker::new(CheckerMode::Off);
    off.check(&observations).expect("off mode skips");
    assert!(off.violations().is_empty());
}

#[test]
fn cross_model_bundle_records_summary_and_stable_digest() {
    let violations = vec![
        Violation {
            rule: "cross_model_invariant_metric",
            addr: 0,
            size: MemAccessSize::U32,
            kind: MemAccessKind::Read,
            initiator: 0,
            detail: "invariant metric 'jobs' differs: functional=1 loose=2".to_string(),
        },
        violation("unmapped", 0x3000),
    ];
    let summary = CrossModelSummary {
        models: vec!["functional".to_string(), "loose".to_string()],
        rules: vec![
            "cross_model_canonical_event",
            "cross_model_invariant_metric",
            "cross_model_tolerance",
        ],
    };
    let first = CheckerBundle::from_violations_with_cross_model(
        CheckerMode::Warn,
        violations.clone(),
        Some(summary.clone()),
    );
    let document = first.document();
    assert_eq!(
        document["cross_model"]["models"],
        json!(["functional", "loose"])
    );
    assert_eq!(
        document["cross_model"]["rules"].as_array().unwrap().len(),
        3
    );
    assert!(document["cross_model"]["rules"]
        .as_array()
        .unwrap()
        .contains(&json!("cross_model_canonical_event")));
    assert!(document["digest"].is_string());
    // The digest covers the cross_model section: removing it changes the
    // digest, and identical inputs produce identical digests.
    let second = CheckerBundle::from_violations_with_cross_model(
        CheckerMode::Warn,
        violations.clone(),
        Some(summary.clone()),
    );
    assert_eq!(second.document()["digest"], document["digest"]);
    let without = CheckerBundle::from_violations(CheckerMode::Warn, violations.clone());
    assert_ne!(without.document()["digest"], document["digest"]);
    // The cross-model rules show up in the rule summary.
    assert!(first
        .summary()
        .by_rule
        .iter()
        .any(|(rule, count)| rule == "cross_model_invariant_metric" && *count == 1));
}

#[test]
fn cross_model_checker_treats_empty_and_consistent_observations_as_clean() {
    use rhetsim_kit::conformance::{CanonicalEvent, CrossModelObservation};
    use std::collections::BTreeMap;

    // Empty observations: nothing to compare, nothing to report.
    for mode in [CheckerMode::Off, CheckerMode::Warn, CheckerMode::Fail] {
        let checker = CrossModelChecker::new(mode);
        checker.check(&[]).expect("empty observations must pass");
        assert!(checker.violations().is_empty());
    }

    // Identical observations: Fail mode must not reject a clean pair.
    let base = CrossModelObservation {
        unit: String::new(),
        model: "functional".to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: true,
        canonical_events: vec![CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1")],
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        tolerances: Vec::new(),
    };
    let identical = base.clone();
    let fail = CrossModelChecker::new(CheckerMode::Fail);
    fail.check(&[base, identical])
        .expect("consistent observations must pass Fail mode");
    assert!(fail.violations().is_empty());
}

#[test]
fn cross_model_summary_formats_unit_models_and_applied_rules() {
    use rhetsim_kit::class::ModelTolerance;
    use rhetsim_kit::conformance::CrossModelObservation;
    use std::collections::BTreeMap;
    let observation = |model: &str, tolerance: Option<ModelTolerance>| CrossModelObservation {
        unit: "u0".to_string(),
        model: model.to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: false,
        canonical_events: Vec::new(),
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        tolerances: tolerance.into_iter().collect(),
    };
    let observations = vec![
        observation("functional", None),
        observation(
            "loose",
            Some(ModelTolerance::new("jobs", "functional", 0, 0)),
        ),
    ];
    let summary = cross_model_summary(&observations);
    assert_eq!(
        summary.models,
        vec!["u0:functional".to_string(), "u0:loose".to_string()]
    );
    assert_eq!(
        summary.rules,
        vec!["cross_model_invariant_metric", "cross_model_tolerance"]
    );
}
