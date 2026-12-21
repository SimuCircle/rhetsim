use rhetsim_component_conformance::conformance::*;
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentRole, ConfidenceLevel, ModelDesc, ModelEvidence,
    ModelGuarantees,
};
use rhetsim_kit::conformance::CaseResult;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitCaps, UnitId};

const METRICS: &[MetricDesc] = &[
    MetricDesc {
        name: "jobs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "jobs",
    },
    MetricDesc {
        name: "duration_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Gauge,
        invariant: false,
        description: "duration",
    },
];

struct FixtureUnit {
    id: UnitId,
    fidelity: FidelityLevel,
}

impl Unit for FixtureUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "conformance-fixture"
    }
}

unit_capabilities! {
    FixtureUnit {
        mem_target: |this| {
            Some(this)
        },
        metrics_source: |this| {
            Some(this)
        },
    }
}

impl MemTarget for FixtureUnit {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        0x100
    }

    fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        Ok(0)
    }

    fn write(&self, _offset: u64, _size: MemAccessSize, _val: u64) -> RhetResult<()> {
        Ok(())
    }
}

impl MetricsSource for FixtureUnit {
    fn metric_descs(&self) -> &[MetricDesc] {
        METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let (jobs, duration) = if self.fidelity == FidelityLevel::Functional {
            (1, 0)
        } else {
            (2, 100)
        };
        vec![
            MetricSample {
                name: "jobs",
                value: jobs,
            },
            MetricSample {
                name: "duration_ns",
                value: duration,
            },
        ]
    }
}

fn fixture_class(loose_guarantees: ModelGuarantees) -> ComponentClass {
    let evidence = ModelEvidence::analytical("test accounting assumption")
        .reference("conformance unit test")
        .confidence(ConfidenceLevel::Low, None);
    let models = [
        ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)
            .metrics(METRICS),
        ModelDesc::new("loose", FidelityLevel::Loose)
            .guarantees(loose_guarantees)
            .metrics(METRICS)
            .evidence(evidence),
    ];
    ComponentClass::builder("conformance-fixture", ComponentCategory::Misc)
        .version("1.0.0")
        .explicit_caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .models(&models)
        .unit_factory(|ctx| {
            Ok(Box::new(FixtureUnit {
                id: ctx.id.clone(),
                fidelity: ctx.fidelity,
            }))
        })
        .build()
        .expect("fixture class")
}

fn cross_case(class: ComponentClass) -> CaseResult {
    let report = Conformance::new(class)
        .config(serde_json::json!({}))
        .cross_model("fixture", |level, platform| {
            let value = if level == FidelityLevel::Functional {
                1
            } else {
                2
            };
            platform
                .mmio_write(0, MemAccessSize::U32, value)
                .map_err(|error| error.to_string())
        })
        .run();
    assert!(!report.passed());
    report
        .cases
        .into_iter()
        .find(|case| case.name == "fixture")
        .expect("cross-model case")
}

#[test]
fn cross_model_consumes_io_contract_and_preserves_invariant_guarantees() {
    let enabled = fixture_class(ModelGuarantees {
        io_contract: true,
        preserves_invariant_metrics: true,
        latency_modeled: false,
        deferred_completion: false,
        deterministic: true,
    });
    let case = cross_case(enabled);
    assert!(!case.ok);
    assert!(
        case.detail.contains("cross_model_canonical_event"),
        "{}",
        case.detail
    );
    assert!(
        case.detail.contains("cross_model_invariant_metric"),
        "{}",
        case.detail
    );

    let disabled = fixture_class(ModelGuarantees {
        io_contract: false,
        preserves_invariant_metrics: false,
        latency_modeled: false,
        deferred_completion: false,
        deterministic: true,
    });
    let report = Conformance::new(disabled)
        .config(serde_json::json!({}))
        .cross_model("fixture", |level, platform| {
            let value = if level == FidelityLevel::Functional {
                1
            } else {
                2
            };
            platform
                .mmio_write(0, MemAccessSize::U32, value)
                .map_err(|error| error.to_string())
        })
        .run();
    assert!(
        report.passed(),
        "disabled guarantees should skip canonical/invariant checks: {:?}",
        report.cases
    );
}

#[test]
fn cross_model_rejects_deferred_guarantee_without_timing_progress() {
    let class = fixture_class(ModelGuarantees::EVENT_TIMED);
    let report = Conformance::new(class)
        .config(serde_json::json!({}))
        .cross_model("fixture", |_level, platform| {
            platform
                .mmio_write(0, MemAccessSize::U32, 1)
                .map_err(|error| error.to_string())
        })
        .run();
    let case = report
        .cases
        .into_iter()
        .find(|case| case.name == "fixture")
        .expect("cross-model case");
    assert!(!case.ok);
    assert!(
        case.detail.contains("deferred_completion"),
        "{}",
        case.detail
    );
}

#[test]
fn conformance_rejects_role_without_matching_capability() {
    let mut class = fixture_class(ModelGuarantees::FUNCTIONAL);
    class.roles.push(ComponentRole::Console);
    let report = Conformance::new(class).config(serde_json::json!({})).run();
    assert!(!report.passed());
    let realize = report
        .cases
        .iter()
        .find(|case| case.name == "realize")
        .expect("realize case");
    assert!(!realize.ok);
    assert!(realize.detail.contains("Console"), "{}", realize.detail);
}

#[test]
fn evidence_writer_emits_json_and_markdown_files() {
    let class = fixture_class(ModelGuarantees::FUNCTIONAL);
    let report = Conformance::new(class).config(serde_json::json!({})).run();
    assert!(report.passed(), "{:?}", report.cases);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-conformance-evidence-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let json_path = write_evidence_to(&report, &dir).expect("write evidence");
    assert_eq!(
        json_path,
        dir.join(format!("{}-conformance.json", report.kind))
    );
    let markdown_path = dir.join(format!("{}-conformance.md", report.kind));
    assert_eq!(
        std::fs::read_to_string(&json_path).expect("json"),
        report.to_json()
    );
    assert_eq!(
        std::fs::read_to_string(&markdown_path).expect("markdown"),
        report.to_markdown()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
