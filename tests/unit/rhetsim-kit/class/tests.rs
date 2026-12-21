use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::OmniResult;
use rhetsim_core::metrics::MetricDesc;
use rhetsim_core::metrics::{MetricKind, MetricUnit};
use rhetsim_core::unit::UnitId;
use rhetsim_core::unit::{Unit, UnitCapsSchema};
use rhetsim_kit::class::*;
use rhetsim_kit::context::ComponentBuildCtx;

const JOBS: MetricDesc = MetricDesc {
    name: "jobs",
    unit: MetricUnit::Count,
    kind: MetricKind::Counter,
    invariant: true,
    description: "completed jobs",
};

#[test]
fn model_desc_defaults_to_functional_guarantees() {
    let model = ModelDesc::new("functional", FidelityLevel::Functional);
    assert_eq!(model.guarantees, ModelGuarantees::FUNCTIONAL);
    assert!(model.metrics.is_empty());
    assert_eq!(model.level(), FidelityLevel::Functional);
}

#[test]
fn model_desc_builders_set_guarantees_and_metrics() {
    let model = ModelDesc::new("loose", FidelityLevel::Loose)
        .guarantees(ModelGuarantees::EVENT_TIMED)
        .metrics(&[JOBS]);
    assert!(model.guarantees.deferred_completion);
    assert_eq!(model.metrics, vec![JOBS]);
}

#[test]
fn model_desc_serializes_guarantees_and_metrics() {
    let model = ModelDesc::new("loose", FidelityLevel::Loose)
        .guarantees(ModelGuarantees::ACCOUNTING)
        .metrics(&[JOBS]);
    let json = serde_json::to_value(&model).expect("serialize model");
    assert_eq!(json["name"], "loose");
    assert_eq!(json["fidelity"], "loose");
    assert_eq!(json["guarantees"]["latency_modeled"], true);
    assert_eq!(json["guarantees"]["deferred_completion"], false);
    assert_eq!(json["metrics"][0]["name"], "jobs");
    assert_eq!(json["metrics"][0]["invariant"], true);
    assert_eq!(json["evidence"]["kind"], "unverified");
    assert_eq!(json["tolerances"], serde_json::json!([]));
}

#[test]
fn model_desc_serializes_tolerance_envelope() {
    let model = ModelDesc::new("approx", FidelityLevel::Approximate)
        .tolerance(ModelTolerance::new("last_duration_ns", "loose", 100, 5));
    assert_eq!(model.tolerances.len(), 1);
    let json = serde_json::to_value(&model).expect("serialize model");
    assert_eq!(json["tolerances"][0]["metric"], "last_duration_ns");
    assert_eq!(json["tolerances"][0]["reference"], "loose");
    assert_eq!(json["tolerances"][0]["relative_pct"], 100);
    assert_eq!(json["tolerances"][0]["absolute"], 5);
}

#[test]
fn model_desc_serializes_evidence() {
    let evidence = ModelEvidence::calibrated("benchmark regression", "calib/v1")
        .confidence(ConfidenceLevel::Medium, Some(5));
    let model = ModelDesc::new("loose", FidelityLevel::Loose)
        .guarantees(ModelGuarantees::EVENT_TIMED)
        .evidence(evidence);
    assert_eq!(model.evidence.kind, EvidenceKind::Calibrated);
    assert_eq!(model.evidence.kind.rank(), 2);
    assert_eq!(
        model.evidence.confidence.map(ConfidenceLevel::rank),
        Some(1)
    );
    let json = serde_json::to_value(&model).expect("serialize model");
    assert_eq!(json["evidence"]["kind"], "calibrated");
    assert_eq!(json["evidence"]["method"], "benchmark regression");
    assert_eq!(json["evidence"]["reference"], "calib/v1");
    assert_eq!(json["evidence"]["confidence"], "medium");
    assert_eq!(json["evidence"]["error_bound_pct"], 5);
}

struct DummyUnit {
    id: UnitId,
    kind: &'static str,
}

impl Unit for DummyUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }
}

rhetsim_kit::unit::unit_capabilities! {
    DummyUnit {
    }
}

fn make_factory(
    kind: &'static str,
) -> impl Fn(&ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> + Send + Sync + 'static {
    move |ctx| {
        Ok(Box::new(DummyUnit {
            id: ctx.id.clone(),
            kind,
        }))
    }
}

fn build_ctx<'a>(
    id: &'a UnitId,
    domain: &'a rhetsim_kit::registry::DomainPath,
    config: &'a serde_json::Value,
    level: FidelityLevel,
) -> ComponentBuildCtx<'a> {
    ComponentBuildCtx {
        id,
        domain,
        kind: "dummy",
        config,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: level,
        manifest_dir: std::path::Path::new("."),
        boot: None,
        mem_bus: None,
        world: Default::default(),
        function_reset: None,
        clock: None,
        timeline: None,
        trace_sink: None,
        services: Default::default(),
    }
}

#[test]
fn factory_for_selects_the_model_factory() {
    let class = ComponentClass::builder("dummy", ComponentCategory::Misc)
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional),
            ModelDesc::new("loose", FidelityLevel::Loose).evidence(
                ModelEvidence::analytical("unit-test accounting")
                    .reference("class.rs unit test")
                    .confidence(ConfidenceLevel::Low, None),
            ),
        ])
        .unit_factory(make_factory("functional"))
        .unit_model_factory(FidelityLevel::Loose, make_factory("loose"))
        .build()
        .expect("class");
    let id = UnitId::new("dut");
    let domain = rhetsim_kit::registry::DomainPath::root();
    let config = serde_json::json!({});
    let ctx = build_ctx(&id, &domain, &config, FidelityLevel::Loose);
    let ComponentFactory::Unit(factory) = class.factory_for(FidelityLevel::Loose) else {
        panic!("unit factory");
    };
    let unit = factory(&ctx).expect("build loose unit");
    assert_eq!(unit.kind(), "loose");
    let ComponentFactory::Unit(factory) = class.factory_for(FidelityLevel::Functional) else {
        panic!("unit factory");
    };
    let unit = factory(&ctx).expect("build functional unit");
    assert_eq!(unit.kind(), "functional");
    assert_eq!(
        class.model_name(FidelityLevel::Loose),
        Some("loose"),
        "model name"
    );
}

#[test]
fn models_must_cover_declared_fidelities() {
    let Err(error) = ComponentClass::builder("dummy", ComponentCategory::Misc)
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .unit_factory(make_factory("functional"))
        .build()
    else {
        panic!("missing model must be rejected");
    };
    assert!(
        format!("{error}").contains("do not cover"),
        "unexpected error: {error}"
    );
}

#[test]
fn build_rejects_non_functional_fidelity_without_models() {
    let Err(error) = ComponentClass::builder("dummy", ComponentCategory::Misc)
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .unit_factory(make_factory("functional"))
        .build()
    else {
        panic!("non-functional fidelity without models must be rejected");
    };
    assert!(
        format!("{error}").contains("requires a model declaration with evidence"),
        "unexpected error: {error}"
    );
}

#[test]
fn build_rejects_unverified_timing_model() {
    let Err(error) = ComponentClass::builder("dummy", ComponentCategory::Misc)
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional),
            ModelDesc::new("loose", FidelityLevel::Loose),
        ])
        .unit_factory(make_factory("functional"))
        .build()
    else {
        panic!("unverified timing model must be rejected");
    };
    assert!(
        format!("{error}").contains("requires analytical or stronger evidence"),
        "unexpected error: {error}"
    );
}

#[test]
fn model_factory_level_must_be_declared() {
    let Err(error) = ComponentClass::builder("dummy", ComponentCategory::Misc)
        .fidelities(&[FidelityLevel::Functional])
        .unit_model_factory(FidelityLevel::Loose, make_factory("loose"))
        .unit_factory(make_factory("functional"))
        .build()
    else {
        panic!("undeclared model factory must be rejected");
    };
    assert!(
        format!("{error}").contains("undeclared fidelity"),
        "unexpected error: {error}"
    );
}

#[test]
fn invariant_metric_definitions_must_match_across_models() {
    const BYTES: MetricDesc = MetricDesc {
        name: "jobs",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: true,
        description: "conflicting definition",
    };
    let Err(error) = ComponentClass::builder("dummy", ComponentCategory::Misc)
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional).metrics(&[JOBS]),
            ModelDesc::new("loose", FidelityLevel::Loose).metrics(&[BYTES]),
        ])
        .unit_factory(make_factory("functional"))
        .build()
    else {
        panic!("conflicting invariant metrics must be rejected");
    };
    assert!(
        format!("{error}").contains("conflicting definitions"),
        "unexpected error: {error}"
    );
}

#[test]
fn unit_caps_schema_sets_class_caps_and_source() {
    let class = ComponentClass::builder("schema-dummy", ComponentCategory::Misc)
        .unit_caps::<DummyUnit>()
        .unit_factory(make_factory("schema-dummy"))
        .build()
        .expect("class");
    assert_eq!(class.caps, DummyUnit::declared_caps());
    assert_eq!(
        class.schema_declared_caps(),
        Some(DummyUnit::declared_caps())
    );

    let explicit = ComponentClass::builder("explicit-dummy", ComponentCategory::Misc)
        .unit_caps::<DummyUnit>()
        .explicit_caps(rhetsim_kit::unit::UnitCaps::ADDRESSABLE)
        .unit_factory(make_factory("explicit-dummy"))
        .build()
        .expect("class");
    assert_eq!(explicit.caps, rhetsim_kit::unit::UnitCaps::ADDRESSABLE);
    assert_eq!(explicit.schema_declared_caps(), None);
}
