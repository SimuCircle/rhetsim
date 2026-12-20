//! Multi-fidelity test fixture for cross-model runtime tests.
//!
//! Registered only by test catalogs and the fixture CLI, never by the
//! production `builtin_catalog`.

use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::OmniResult;
use rhetsim_core::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::class::{
    ConfidenceLevel, ModelDesc, ModelEvidence, ModelGuarantees, ModelTolerance,
};
use rhetsim_kit::{ComponentBuildCtx, ComponentCategory, ComponentClass, ComponentError};

/// Canonical kind of the fixture component.
pub const KIND: &str = "rhetsim-fixture-cross-model";

const METRICS: &[MetricDesc] = &[
    MetricDesc {
        name: "jobs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "completed jobs",
    },
    MetricDesc {
        name: "duration_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Gauge,
        invariant: false,
        description: "modeled job duration",
    },
];

/// Typed manifest configuration for the fixture component.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct CrossModelFixtureConfig {
    /// Behavior switch: `""`/`clean`, `event_mismatch`, `invariant_mismatch`,
    /// or `tolerance_mismatch`.
    #[serde(default)]
    pub mode: String,
}

/// Minor fixture unit exposing deterministic metrics and a DMA completion
/// trace event during construction.
pub struct CrossModelUnit {
    id: UnitId,
    jobs: u64,
    duration_ns: u64,
}

impl Unit for CrossModelUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self)
    }
}

impl MetricsSource for CrossModelUnit {
    fn metric_descs(&self) -> &[MetricDesc] {
        METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        vec![
            MetricSample {
                name: "jobs",
                value: self.jobs,
            },
            MetricSample {
                name: "duration_ns",
                value: self.duration_ns,
            },
        ]
    }
}

fn build_unit(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let config = ctx.config::<CrossModelFixtureConfig>()?;
    let non_functional = ctx.fidelity != FidelityLevel::Functional;
    let event = if config.mode == "event_mismatch" && non_functional {
        "complete job=2"
    } else {
        "complete job=1"
    };
    ctx.trace(KIND).event("dma", event);
    let jobs = if config.mode == "invariant_mismatch" && non_functional {
        2
    } else {
        1
    };
    let duration_ns = if config.mode == "tolerance_mismatch" && non_functional {
        200
    } else {
        100
    };
    Ok(Box::new(CrossModelUnit {
        id: ctx.id.clone(),
        jobs,
        duration_ns,
    }))
}

/// Component class metadata and factory for the fixture.
pub fn cross_model_fixture_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional)
                .guarantees(ModelGuarantees::FUNCTIONAL)
                .metrics(METRICS),
            ModelDesc::new("loose", FidelityLevel::Loose)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .metrics(METRICS)
                .evidence(
                    ModelEvidence::analytical("cross-model fixture model")
                        .reference("tests/fixtures/cross_model")
                        .confidence(ConfidenceLevel::Low, None),
                )
                .tolerance(ModelTolerance::new("duration_ns", "functional", 10, 0)),
        ])
        .config::<CrossModelFixtureConfig>()
        .unit_factory(build_unit)
        .build()
}
