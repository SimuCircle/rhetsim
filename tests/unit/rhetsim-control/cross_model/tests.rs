use rhetsim_control::cross_model::*;
use rhetsim_kit::conformance::CanonicalEventKind;
use rhetsim_kit::TraceEvent;
use rhetsim_kit::TraceSink;
use std::sync::Arc;

#[test]
fn recorder_translates_canonical_categories_only() {
    let recorder = CanonicalEventRecorder::new();
    let sink: &dyn TraceSink = &recorder;
    sink.emit(TraceEvent {
        target: "kpu0".to_string(),
        unit: None,
        category: "dma".to_string(),
        message: "complete job=1".to_string(),
    });
    sink.emit(TraceEvent {
        target: "plic0".to_string(),
        unit: None,
        category: "irq".to_string(),
        message: "raise 1".to_string(),
    });
    sink.emit(TraceEvent {
        target: "kpu0".to_string(),
        unit: None,
        category: "debug".to_string(),
        message: "ignored".to_string(),
    });
    let events = recorder.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, CanonicalEventKind::Dma);
    assert_eq!(events[1].kind, CanonicalEventKind::Irq);
    assert!(!recorder.is_empty());
}

#[test]
fn fanout_reaches_every_sink() {
    let first = Arc::new(CanonicalEventRecorder::new());
    let second = Arc::new(CanonicalEventRecorder::new());
    let fanout = FanoutTraceSink::new(vec![
        Arc::clone(&first) as Arc<dyn TraceSink>,
        Arc::clone(&second) as Arc<dyn TraceSink>,
    ]);
    fanout.emit(TraceEvent {
        target: "dev0".to_string(),
        unit: None,
        category: "dma".to_string(),
        message: "complete job=1".to_string(),
    });
    assert_eq!(first.events().len(), 1);
    assert_eq!(second.events().len(), 1);
    assert_eq!(second.events()[0].kind, CanonicalEventKind::Dma);
}

#[test]
fn recorder_scopes_canonical_events_by_unit() {
    let recorder = CanonicalEventRecorder::new();
    let sink: &dyn TraceSink = &recorder;
    sink.emit(TraceEvent {
        target: "dev".to_string(),
        unit: Some("u0".to_string()),
        category: "dma".to_string(),
        message: "complete job=1".to_string(),
    });
    sink.emit(TraceEvent {
        target: "dev".to_string(),
        unit: Some("u1".to_string()),
        category: "dma".to_string(),
        message: "complete job=2".to_string(),
    });
    sink.emit(TraceEvent {
        target: "dev".to_string(),
        unit: None,
        category: "dma".to_string(),
        message: "unscoped".to_string(),
    });
    assert_eq!(recorder.events().len(), 3);
    let u0 = recorder.events_for_unit("u0");
    assert_eq!(u0.len(), 1);
    assert_eq!(u0[0].detail, "complete job=1");
    let u1 = recorder.events_for_unit("u1");
    assert_eq!(u1.len(), 1);
    assert_eq!(u1[0].detail, "complete job=2");
    assert!(recorder.events_for_unit("u2").is_empty());
}

fn realize_fixture(
    fidelity: rhetsim_manifest::FidelityRequest,
    recorder: Arc<CanonicalEventRecorder>,
) -> (
    Arc<rhetsim_kit::ComponentCatalog>,
    rhetsim_realizer::Platform,
) {
    let mut catalog = rhetsim_kit::ComponentCatalog::new();
    catalog
        .insert(rhetsim_fixture_cross_model::cross_model_fixture_class().expect("fixture class"))
        .expect("insert fixture class");
    let catalog = Arc::new(catalog);
    let manifest = rhetsim_manifest::load_from_str(
        r#"
name = "collector-fixture"
[[units]]
id = "u0"
kind = "rhetsim-fixture-cross-model"
[[units]]
id = "u1"
kind = "rhetsim-fixture-cross-model"
[units.config]
mode = "tolerance_mismatch"
"#,
    )
    .expect("parse manifest");
    let mut expanded = rhetsim_manifest::Expander::new()
        .expand_with_catalog(&manifest, &catalog)
        .expect("expand manifest");
    for unit in &mut expanded.domains[0].units {
        unit.fidelity = Some(fidelity);
    }
    let sink: Arc<dyn TraceSink> = recorder;
    let platform = rhetsim_realizer::Realizer::with_catalog(Arc::clone(&catalog))
        .with_clock(rhetsim_kit::Clock::manual())
        .with_trace_sink(sink)
        .realize_expanded(&expanded, std::path::Path::new(""))
        .expect("realize fixture");
    (catalog, platform)
}

#[test]
fn collector_scopes_metrics_events_and_model_metadata_per_unit() {
    use rhetsim_core::backend::timing::FidelityLevel;
    use rhetsim_kit::conformance::{compare_cross_model_observations, CrossModelRule};

    let functional_recorder = Arc::new(CanonicalEventRecorder::new());
    let (catalog, functional_platform) = realize_fixture(
        rhetsim_manifest::FidelityRequest::Functional,
        Arc::clone(&functional_recorder),
    );
    let functional_obs = collect_cross_model_observations(
        &functional_platform,
        &catalog,
        FidelityLevel::Functional,
        true,
        &functional_recorder,
    );
    assert_eq!(functional_obs.len(), 2);

    let loose_recorder = Arc::new(CanonicalEventRecorder::new());
    let (_, loose_platform) = realize_fixture(
        rhetsim_manifest::FidelityRequest::Loose,
        Arc::clone(&loose_recorder),
    );
    let loose_obs = collect_cross_model_observations(
        &loose_platform,
        &catalog,
        FidelityLevel::Loose,
        true,
        &loose_recorder,
    );
    assert_eq!(loose_obs.len(), 2);
    let u0 = loose_obs
        .iter()
        .find(|observation| observation.unit == "u0")
        .expect("u0 observation");
    let u1 = loose_obs
        .iter()
        .find(|observation| observation.unit == "u1")
        .expect("u1 observation");
    assert_eq!(u0.model, "loose");
    assert!(u0.io_contract);
    assert!(u0.preserves_invariant_metrics);
    assert!(u0.canonical_events_comparable);
    assert_eq!(u0.tolerances.len(), 1);
    assert_eq!(u0.tolerances[0].reference, "functional");
    assert_eq!(u0.canonical_events.len(), 1);
    assert_eq!(u0.canonical_events[0].detail, "complete job=1");
    assert_eq!(u0.metrics["duration_ns"], 100);
    assert_eq!(u1.metrics["duration_ns"], 200);
    assert_eq!(u1.canonical_events.len(), 1);

    let mut all = functional_obs;
    all.extend(loose_obs);
    let findings = compare_cross_model_observations(&all);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, CrossModelRule::MetricTolerance);
    assert!(findings[0].detail.contains("unit 'u1'"), "{findings:?}");
    assert!(!findings[0].detail.contains("unknown model"));

    let non_deterministic = collect_cross_model_observations(
        &loose_platform,
        &catalog,
        FidelityLevel::Loose,
        false,
        &loose_recorder,
    );
    assert!(non_deterministic
        .iter()
        .all(|observation| !observation.canonical_events_comparable));
}
