use rhetsim_kit::class::ConfidenceLevel;
use rhetsim_kit::class::ModelDesc;
use rhetsim_kit::class::ModelEvidence;
use rhetsim_kit::class::ModelTolerance;
use rhetsim_kit::class::{ComponentCategory, ComponentClass, ModelGuarantees};
use rhetsim_kit::conformance::*;
use rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_kit::rhetsim_core::metrics::{MetricDesc, MetricKind, MetricUnit};

const METRIC: &[MetricDesc] = &[MetricDesc {
    name: "jobs",
    unit: MetricUnit::Count,
    kind: MetricKind::Counter,
    invariant: true,
    description: "test job count",
}];

fn class_with(models: Vec<ModelDesc>, fidelities: &[FidelityLevel]) -> ComponentClass {
    let mut class = ComponentClass::builder("test-evidence", ComponentCategory::Misc)
        .version("1.0.0")
        .unit_factory(|_ctx| {
            Err(rhetsim_kit::rhetsim_core::error::RhetError::NotSupported(
                "test class",
            ))
        })
        .build()
        .expect("class");
    // `ComponentClassBuilder::build` now rejects invalid declarations
    // upstream, so overwrite the public fields to exercise check_models
    // directly on otherwise-unbuildable classes.
    class.models = models;
    class.fidelities = fidelities.to_vec();
    class
}

fn timed_model(level: FidelityLevel, evidence: ModelEvidence) -> ModelDesc {
    ModelDesc::new("timed", level)
        .guarantees(ModelGuarantees::ACCOUNTING)
        .metrics(METRIC)
        .evidence(evidence)
}

fn analytical() -> ModelEvidence {
    ModelEvidence::analytical("resource accounting from architectural assumptions")
        .reference("docs/design/evidence.md")
        .confidence(ConfidenceLevel::Low, None)
}

#[test]
fn functional_model_can_be_unverified() {
    let class = class_with(
        vec![ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC)],
        &[FidelityLevel::Functional],
    );
    assert!(check_models(&class).is_ok());
}

#[test]
fn empty_models_allowed_for_functional_only_class() {
    let class = class_with(Vec::new(), &[FidelityLevel::Functional]);
    assert!(check_models(&class).is_ok());
}

#[test]
fn empty_models_rejected_for_non_functional_class() {
    let error = check_models(&class_with(
        Vec::new(),
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    ))
    .expect_err("non-functional empty models must fail");
    assert!(
        error.contains("requires a model declaration with evidence"),
        "{error}"
    );
}

#[test]
fn functional_model_must_not_claim_timing() {
    let model = ModelDesc::new("functional", FidelityLevel::Functional)
        .guarantees(ModelGuarantees::ACCOUNTING)
        .metrics(METRIC);
    let class = class_with(vec![model], &[FidelityLevel::Functional]);
    let error = check_models(&class).expect_err("timed functional model must fail");
    assert!(
        error.contains("must not claim latency/deferred completion"),
        "{error}"
    );
}

#[test]
fn non_functional_requires_evidence() {
    let model = timed_model(FidelityLevel::Loose, ModelEvidence::unverified());
    let class = class_with(
        vec![
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
            model,
        ],
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    );
    let error = check_models(&class).expect_err("unverified timing model must fail");
    assert!(
        error.contains("requires analytical or stronger evidence"),
        "{error}"
    );
}

#[test]
fn analytical_evidence_accepts_explicit_low_confidence() {
    let class = class_with(
        vec![
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
            timed_model(FidelityLevel::Approximate, analytical()),
        ],
        &[FidelityLevel::Functional, FidelityLevel::Approximate],
    );
    assert!(check_models(&class).is_ok());
}

#[test]
fn analytical_evidence_rejects_medium_or_high_and_error_bounds() {
    let medium = ModelEvidence::analytical("assumption")
        .reference("doc")
        .confidence(ConfidenceLevel::Medium, None);
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, medium))
        .expect_err("analytical medium must fail");
    assert!(error.contains("cannot claim medium confidence"), "{error}");

    let with_bound = ModelEvidence::analytical("assumption")
        .reference("doc")
        .confidence(ConfidenceLevel::Low, Some(5));
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, with_bound))
        .expect_err("analytical error bound must fail");
    assert!(
        error.contains("must not declare an error_bound_pct"),
        "{error}"
    );
}

#[test]
fn timing_claim_requires_method_reference_and_confidence() {
    let no_reference =
        ModelEvidence::analytical("assumption").confidence(ConfidenceLevel::Low, None);
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, no_reference))
        .expect_err("timing model without reference must fail");
    assert!(error.contains("requires an evidence reference"), "{error}");

    let no_confidence = ModelEvidence::analytical("assumption").reference("doc");
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, no_confidence))
        .expect_err("timing model without confidence must fail");
    assert!(error.contains("explicit confidence level"), "{error}");

    let empty_method = ModelEvidence::analytical("  ")
        .reference("doc")
        .confidence(ConfidenceLevel::Low, None);
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, empty_method))
        .expect_err("empty method must fail");
    assert!(error.contains("non-empty method"), "{error}");
}

#[test]
fn calibrated_evidence_requires_medium_confidence_and_bound() {
    let ok = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
        .confidence(ConfidenceLevel::Medium, Some(7));
    assert!(check_model_evidence(&timed_model(FidelityLevel::Loose, ok)).is_ok());

    let low = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
        .confidence(ConfidenceLevel::Low, Some(7));
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, low))
        .expect_err("calibrated low must fail");
    assert!(error.contains("requires medium confidence"), "{error}");

    let no_bound = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
        .confidence(ConfidenceLevel::Medium, None);
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, no_bound))
        .expect_err("calibrated without error bound must fail");
    assert!(error.contains("requires error_bound_pct"), "{error}");
}

#[test]
fn high_confidence_reserved_for_rtl_or_silicon() {
    let high_calibrated = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
        .confidence(ConfidenceLevel::High, Some(2));
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, high_calibrated))
        .expect_err("calibrated high must fail");
    assert!(error.contains("requires medium confidence"), "{error}");
}

#[test]
fn cycle_accurate_requires_rtl_or_silicon_evidence() {
    let analytical_cycle = timed_model(FidelityLevel::CycleAccurate, analytical());
    let error =
        check_model_evidence(&analytical_cycle).expect_err("analytical cycle_accurate must fail");
    assert!(
        error.contains("requires rtl_cosim or silicon evidence"),
        "{error}"
    );

    let rtl = ModelEvidence::rtl_cosim("lockstep co-simulation", "rtl/accel-commit")
        .confidence(ConfidenceLevel::High, Some(1));
    let ok = timed_model(FidelityLevel::CycleAccurate, rtl);
    assert!(check_model_evidence(&ok).is_ok());

    let rtl_low = ModelEvidence::rtl_cosim("lockstep co-simulation", "rtl/accel-commit")
        .confidence(ConfidenceLevel::Low, Some(1));
    let error = check_model_evidence(&timed_model(FidelityLevel::CycleAccurate, rtl_low.clone()))
        .expect_err("low confidence cycle_accurate must fail");
    assert!(
        error.contains("requires medium or high confidence"),
        "{error}"
    );
    let error = check_model_evidence(&timed_model(FidelityLevel::Loose, rtl_low))
        .expect_err("low confidence rtl_cosim must fail");
    assert!(
        error.contains("rtl_cosim evidence requires medium or high confidence"),
        "{error}"
    );
}

#[test]
fn unverified_evidence_rejects_metadata() {
    let mut evidence = ModelEvidence::unverified();
    evidence.method = "looks calibrated".to_string();
    let model = ModelDesc::new("functional", FidelityLevel::Functional).evidence(evidence);
    let error = check_model_evidence(&model).expect_err("unverified metadata must fail");
    assert!(
        error.contains("unverified evidence must not declare"),
        "{error}"
    );
}

#[test]
fn class_models_cover_declared_fidelities_and_evidence() {
    let bad = class_with(
        vec![
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
            timed_model(
                FidelityLevel::Loose,
                ModelEvidence::analytical("assumption"),
            ),
        ],
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    );
    let error = check_models(&bad).expect_err("missing reference/confidence must fail");
    assert!(error.contains("model 'timed'"), "{error}");

    let good = class_with(
        vec![
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
            timed_model(FidelityLevel::Loose, analytical()),
        ],
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    );
    assert!(check_models(&good).is_ok());
}

#[test]
fn tolerance_rejects_missing_non_invariant_metric_and_self_reference() {
    let timed_a = timed_model(FidelityLevel::Loose, analytical());
    let mut timed_b = timed_model(FidelityLevel::Approximate, analytical());
    timed_b.name = "approx".to_string();
    timed_b.tolerances = vec![ModelTolerance::new("jobs", "timed", 10, 0)];
    let class = class_with(
        vec![
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
            timed_a.clone(),
            timed_b,
        ],
        &[
            FidelityLevel::Functional,
            FidelityLevel::Loose,
            FidelityLevel::Approximate,
        ],
    );
    let error = check_models(&class).expect_err("invariant tolerance must fail");
    assert!(error.contains("is invariant"), "{error}");

    let mut bad = timed_a;
    bad.tolerances = vec![ModelTolerance::new("jobs", "timed", 10, 0)];
    let class = class_with(
        vec![
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
            bad,
        ],
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    );
    let error = check_models(&class).expect_err("self tolerance must fail");
    assert!(error.contains("references itself"), "{error}");
}

#[test]
fn tolerance_validation_accepts_non_invariant_metric_reference() {
    const DURATION: &[MetricDesc] = &[MetricDesc {
        name: "duration_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Gauge,
        invariant: false,
        description: "duration",
    }];
    let reference = timed_model(FidelityLevel::Loose, analytical())
        .metrics(DURATION)
        .tolerance(ModelTolerance::new("duration_ns", "functional", 0, 0));
    let mut reference = reference;
    reference.name = "loose".to_string();
    let functional = ModelDesc::new("functional", FidelityLevel::Functional).metrics(DURATION);
    let mut candidate = timed_model(FidelityLevel::Approximate, analytical())
        .metrics(DURATION)
        .tolerance(ModelTolerance::new("duration_ns", "loose", 100, 0));
    candidate.name = "approx".to_string();
    let class = class_with(
        vec![functional, reference, candidate],
        &[
            FidelityLevel::Functional,
            FidelityLevel::Loose,
            FidelityLevel::Approximate,
        ],
    );
    assert!(check_models(&class).is_ok());

    let mut bad_ref = timed_model(FidelityLevel::Approximate, analytical())
        .metrics(DURATION)
        .tolerance(ModelTolerance::new("duration_ns", "missing", 100, 0));
    bad_ref.name = "approx".to_string();
    let functional = ModelDesc::new("functional", FidelityLevel::Functional).metrics(DURATION);
    let mut loose = timed_model(FidelityLevel::Loose, analytical()).metrics(DURATION);
    loose.name = "loose".to_string();
    let class = class_with(
        vec![functional, loose, bad_ref],
        &[
            FidelityLevel::Functional,
            FidelityLevel::Loose,
            FidelityLevel::Approximate,
        ],
    );
    let error = check_models(&class).expect_err("unknown reference must fail");
    assert!(error.contains("unknown model 'missing'"), "{error}");
}

#[test]
fn canonical_event_comparison_reports_first_divergence_and_length() {
    let expected = vec![
        CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1"),
        CanonicalEvent::irq("irq1", "raise"),
        CanonicalEvent::dma("dev", "complete job=1"),
    ];
    let actual = vec![
        CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1"),
        CanonicalEvent::irq("irq1", "raise"),
        CanonicalEvent::dma("dev", "complete job=2"),
    ];
    let error = compare_canonical_events(&expected, &actual).expect_err("mismatch");
    assert!(error.contains("canonical event #2"), "{error}");
    assert!(error.contains("complete job=1"), "{error}");

    let short = vec![expected[0].clone()];
    let error = compare_canonical_events(&expected, &short).expect_err("length mismatch");
    assert!(error.contains("count mismatch"), "{error}");
    assert!(error.contains("first extra: irq|irq1|raise"), "{error}");
}

#[test]
fn tolerance_envelope_uses_absolute_plus_relative_bound() {
    let exact_equal = ModelTolerance::new("duration_ns", "loose", 0, 0);
    assert!(tolerance_allows(100, 100, &exact_equal));
    assert!(!tolerance_allows(100, 101, &exact_equal));

    let relative_only = ModelTolerance::new("duration_ns", "loose", 100, 0);
    assert!(tolerance_allows(100, 200, &relative_only));
    assert!(!tolerance_allows(100, 201, &relative_only));

    let mixed = ModelTolerance::new("duration_ns", "loose", 10, 3);
    assert!(tolerance_allows(100, 113, &mixed));
    assert!(!tolerance_allows(100, 114, &mixed));
    // ceil(101 * 10 / 100) = 11, + 3 = 14
    assert!(tolerance_allows(101, 115, &mixed));
    assert!(!tolerance_allows(101, 116, &mixed));
}

#[test]
fn cross_model_observations_consume_guarantees_and_tolerances() {
    use std::collections::BTreeMap;
    let event = CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1");
    let base = CrossModelObservation {
        unit: String::new(),
        model: "functional".to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: true,
        canonical_events: vec![event.clone()],
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        metrics: BTreeMap::from([("jobs".to_string(), 1), ("duration".to_string(), 0)]),
        tolerances: Vec::new(),
    };
    let mut timed = CrossModelObservation {
        unit: String::new(),
        model: "loose".to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: true,
        canonical_events: vec![event.clone(), CanonicalEvent::dma("dev", "complete job=1")],
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 2)]),
        metrics: BTreeMap::from([("jobs".to_string(), 2), ("duration".to_string(), 100)]),
        tolerances: vec![ModelTolerance::new("duration", "functional", 100, 0)],
    };
    let findings = compare_cross_model_observations(&[base.clone(), timed.clone()]);
    assert!(findings
        .iter()
        .any(|f| f.rule == CrossModelRule::CanonicalEvent));
    assert!(findings
        .iter()
        .any(|f| f.rule == CrossModelRule::InvariantMetric));
    assert!(findings
        .iter()
        .any(|f| f.rule == CrossModelRule::MetricTolerance));

    timed.io_contract = false;
    timed.preserves_invariant_metrics = false;
    timed.tolerances = vec![ModelTolerance::new("duration", "loose", 100, 0)];
    let mut timed2 = timed.clone();
    timed2.metrics.insert("duration".to_string(), 150);
    let findings = compare_cross_model_observations(&[base.clone(), timed, timed2]);
    assert!(findings.is_empty(), "{findings:?}");

    let mut timed = base.clone();
    timed.model = "loose".to_string();
    timed.metrics.insert("duration".to_string(), 100);
    let mut approx = base;
    approx.model = "approx".to_string();
    approx.io_contract = false;
    approx.preserves_invariant_metrics = false;
    approx.metrics.insert("duration".to_string(), 201);
    approx.tolerances = vec![ModelTolerance::new("duration", "loose", 100, 0)];
    let findings = compare_cross_model_observations(&[timed, approx]);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, CrossModelRule::MetricTolerance);
    assert!(
        findings[0].detail.contains("deviates by 101"),
        "{findings:?}"
    );
}

#[test]
fn cross_model_observations_are_grouped_by_unit() {
    use std::collections::BTreeMap;
    let observation =
        |unit: &str,
         model: &str,
         events: Vec<CanonicalEvent>,
         duration: u64,
         tolerance: Option<ModelTolerance>| CrossModelObservation {
            unit: unit.to_string(),
            model: model.to_string(),
            io_contract: true,
            preserves_invariant_metrics: true,
            canonical_events_comparable: true,
            canonical_events: events,
            invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
            metrics: BTreeMap::from([
                ("jobs".to_string(), 1),
                ("duration_ns".to_string(), duration),
            ]),
            tolerances: tolerance.into_iter().collect(),
        };
    let event = CanonicalEvent::dma("dev", "complete job=1");
    let tolerance = || ModelTolerance::new("duration_ns", "functional", 10, 0);
    let observations = vec![
        observation("u0", "functional", vec![event.clone()], 100, None),
        observation("u0", "loose", vec![event.clone()], 100, Some(tolerance())),
        observation("u1", "functional", vec![event.clone()], 100, None),
        observation("u1", "loose", vec![event.clone()], 200, Some(tolerance())),
    ];
    let findings = compare_cross_model_observations(&observations);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, CrossModelRule::MetricTolerance);
    assert!(findings[0].detail.contains("unit 'u1'"), "{findings:?}");
    assert!(
        !findings[0].detail.contains("unknown model"),
        "{findings:?}"
    );
}

#[test]
fn non_deterministic_observations_skip_canonical_rule() {
    use std::collections::BTreeMap;
    let observation = |model: &str, detail: &str, comparable: bool| CrossModelObservation {
        unit: "u0".to_string(),
        model: model.to_string(),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events_comparable: comparable,
        canonical_events: vec![CanonicalEvent::dma("dev", detail)],
        invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        metrics: BTreeMap::from([("jobs".to_string(), 1)]),
        tolerances: Vec::new(),
    };
    let non_deterministic = vec![
        observation("functional", "complete job=1", false),
        observation("loose", "complete job=2", false),
    ];
    let findings = compare_cross_model_observations(&non_deterministic);
    assert!(findings.is_empty(), "{findings:?}");
    let rules = cross_model_applied_rules(&non_deterministic);
    assert!(
        !rules.contains(&CrossModelRule::CanonicalEvent),
        "{rules:?}"
    );
    assert!(
        rules.contains(&CrossModelRule::InvariantMetric),
        "{rules:?}"
    );

    let deterministic = vec![
        observation("functional", "complete job=1", true),
        observation("loose", "complete job=2", true),
    ];
    let findings = compare_cross_model_observations(&deterministic);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, CrossModelRule::CanonicalEvent);
    assert!(findings[0].detail.contains("unit 'u0'"), "{findings:?}");
    assert!(cross_model_applied_rules(&deterministic).contains(&CrossModelRule::CanonicalEvent));

    // A mixed group is not compared canonically either.
    let mixed = vec![
        observation("functional", "complete job=1", true),
        observation("loose", "complete job=2", false),
    ];
    assert!(compare_cross_model_observations(&mixed).is_empty());
}
