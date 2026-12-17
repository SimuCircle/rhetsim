//! Component conformance harness.
//!
//! A component test builds a [`Conformance`] from its class factory, supplies
//! a representative configuration and optional MMIO/IRQ/DMA cases, then calls
//! [`Conformance::run`] (or `run` + `assert_ok`). The harness automatically
//! checks metadata, typed configuration, realize, reset, fidelity selection,
//! multi-instance behavior and unrealize, and writes deterministic evidence
//! when `RHETSIM_CONFORMANCE_DIR` is set.

use crate::platform::TestPlatform;
use rhetsim_kit::conformance::{
    check_config, check_metadata, check_models, compare_cross_model_observations,
    ConformanceReport, CrossModelObservation,
};
use rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_kit::rhetsim_core::metrics::sample as sample_metric;
use rhetsim_kit::rhetsim_core::unit::UnitCaps;
use rhetsim_kit::{ComponentClass, MetricUnit};
use serde_json::Value;
use std::collections::BTreeMap;

type CaseFn = Box<dyn Fn(&TestPlatform) -> Result<(), String>>;
type CrossModelFn = Box<dyn Fn(FidelityLevel, &TestPlatform) -> Result<(), String>>;

/// Conformance suite for one component class.
pub struct Conformance {
    class: ComponentClass,
    config: Value,
    cases: Vec<(String, CaseFn)>,
    cross_models: Vec<(String, CrossModelFn)>,
}

impl Conformance {
    /// Start a suite for `class`.
    pub fn new(class: ComponentClass) -> Self {
        Self {
            class,
            config: Value::Null,
            cases: Vec::new(),
            cross_models: Vec::new(),
        }
    }

    /// Set the representative configuration.
    pub fn config(mut self, config: Value) -> Self {
        self.config = config;
        self
    }

    /// Add a component-specific case (MMIO, IRQ, DMA, ...).
    pub fn case(
        mut self,
        name: &str,
        case: impl Fn(&TestPlatform) -> Result<(), String> + 'static,
    ) -> Self {
        self.cases.push((name.to_string(), Box::new(case)));
        self
    }

    /// Add a model-family case.
    ///
    /// The exercise runs once per declared fidelity and must leave the device
    /// idle while preserving the workload (advance timing for deferred
    /// models). The harness then compares every invariant metric across the
    /// realized models and checks the declared latency guarantee.
    pub fn cross_model(
        mut self,
        name: &str,
        exercise: impl Fn(FidelityLevel, &TestPlatform) -> Result<(), String> + 'static,
    ) -> Self {
        self.cross_models
            .push((name.to_string(), Box::new(exercise)));
        self
    }

    /// Run every automatic and component-specific case.
    pub fn run(self) -> ConformanceReport {
        let mut report = ConformanceReport::new(self.class.kind.clone());
        report.add("metadata", check_metadata(&self.class));
        report.add("models", check_models(&self.class));
        report.add("config", check_config(&self.class, &self.config));

        match TestPlatform::new(
            &self.class,
            self.config.clone(),
            self.class.default_fidelity(),
            1,
        ) {
            Ok(platform) => {
                report.add("realize", check_realize(&self.class, &platform));
                for (name, case) in &self.cases {
                    report.add(name, case(&platform));
                }
                report.add("reset", platform.reset().map_err(|error| error.to_string()));
                report.add(
                    "unrealize",
                    platform.unrealize().map_err(|error| error.to_string()),
                );
            }
            Err(error) => {
                report.add("realize", Err(error));
                for (name, _) in &self.cases {
                    report.add(name, Err("skipped: realize failed".to_string()));
                }
                report.add("reset", Err("skipped: realize failed".to_string()));
                report.add("unrealize", Err("skipped: realize failed".to_string()));
            }
        }

        report.add("fidelity", check_fidelity(&self.class, &self.config));
        report.add(
            "multi_instance",
            check_multi_instance(&self.class, &self.config),
        );
        for (name, exercise) in &self.cross_models {
            report.add(
                name,
                check_cross_model(&self.class, &self.config, exercise.as_ref()),
            );
        }
        let _ = report.write();
        report
    }
}

fn check_cross_model(
    class: &ComponentClass,
    config: &Value,
    exercise: &dyn Fn(FidelityLevel, &TestPlatform) -> Result<(), String>,
) -> Result<(), String> {
    let mut observations = Vec::new();
    for level in &class.fidelities {
        let platform = TestPlatform::new(class, config.clone(), *level, 1)
            .map_err(|error| format!("{}: {error}", level.name()))?;
        exercise(*level, &platform).map_err(|error| format!("{}: {error}", level.name()))?;
        let canonical_events = platform.canonical_events();
        if class
            .caps
            .intersects(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
            && canonical_events.is_empty()
        {
            return Err(format!(
                "{}: exercise produced no canonical MMIO/IRQ/DMA events",
                level.name()
            ));
        }
        let model = class.model_for(*level);
        let (invariant_metrics, metrics) = {
            let unit = platform
                .unit(platform.dut_id().as_str())
                .ok_or_else(|| format!("{}: DUT was not realized", level.name()))?;
            let guard = unit
                .lock()
                .map_err(|_| format!("{}: DUT mutex poisoned", level.name()))?;
            let source = guard.metrics_source().ok_or_else(|| {
                format!(
                    "{}: realized unit does not expose MetricsSource",
                    level.name()
                )
            })?;
            let descs = source.metric_descs();
            let samples = source.sample_metrics();
            if let Some(model) = model {
                for metric in model.metrics.iter().filter(|metric| metric.invariant) {
                    let Some(desc) = descs.iter().find(|desc| desc.name == metric.name) else {
                        return Err(format!(
                            "{}: model metric '{}' is not exposed by the unit",
                            level.name(),
                            metric.name
                        ));
                    };
                    if desc.unit != metric.unit || desc.kind != metric.kind {
                        return Err(format!(
                            "{}: model metric '{}' has a different definition",
                            level.name(),
                            metric.name
                        ));
                    }
                }
                if model.guarantees.latency_modeled {
                    let has_latency = samples.iter().any(|sample| {
                        sample.value > 0
                            && descs.iter().any(|desc| {
                                desc.name == sample.name && desc.unit == MetricUnit::Nanoseconds
                            })
                    });
                    if !has_latency {
                        return Err(format!(
                            "{}: model declares modeled latency but no nanosecond metric is non-zero (advance time in the exercise)",
                            level.name()
                        ));
                    }
                }
            }
            let invariant_metrics: BTreeMap<String, u64> = descs
                .iter()
                .filter(|desc| desc.invariant)
                .map(|desc| {
                    (
                        desc.name.to_string(),
                        sample_metric(&samples, desc.name).unwrap_or(0),
                    )
                })
                .collect();
            let metrics: BTreeMap<String, u64> = samples
                .iter()
                .map(|sample| (sample.name.to_string(), sample.value))
                .collect();
            (invariant_metrics, metrics)
        };
        if let Some(model) = model {
            if model.guarantees.deferred_completion {
                if platform.clock().now_ns() == 0 {
                    return Err(format!(
                        "{}: model '{}' declares deferred_completion but the exercise never advanced modeled time",
                        level.name(),
                        model.name
                    ));
                }
                if platform.next_timing_event_ns().is_some() {
                    return Err(format!(
                        "{}: model '{}' declares deferred_completion but a timing event is still pending after the exercise",
                        level.name(),
                        model.name
                    ));
                }
            }
        }
        observations.push(match model {
            Some(model) => CrossModelObservation {
                model: model.name.clone(),
                io_contract: model.guarantees.io_contract,
                preserves_invariant_metrics: model.guarantees.preserves_invariant_metrics,
                canonical_events,
                invariant_metrics,
                metrics,
                tolerances: model.tolerances.clone(),
            },
            None => CrossModelObservation {
                model: level.name().to_string(),
                io_contract: true,
                preserves_invariant_metrics: true,
                canonical_events,
                invariant_metrics,
                metrics,
                tolerances: Vec::new(),
            },
        });
    }
    let findings = compare_cross_model_observations(&observations);
    if findings.is_empty() {
        return Ok(());
    }
    let details: Vec<String> = findings
        .iter()
        .map(|finding| format!("{}: {}", finding.rule.name(), finding.detail))
        .collect();
    Err(details.join("; "))
}

fn check_realize(class: &ComponentClass, platform: &TestPlatform) -> Result<(), String> {
    let unit = platform
        .unit(platform.dut_id().as_str())
        .ok_or_else(|| "DUT was not realized".to_string())?;
    let guard = unit.lock().map_err(|_| "DUT mutex poisoned".to_string())?;
    if guard.kind() != class.kind {
        return Err(format!(
            "unit kind '{}' does not match class kind '{}'",
            guard.kind(),
            class.kind
        ));
    }
    if class.caps.contains(UnitCaps::ADDRESSABLE) && guard.as_mem_target().is_none() {
        return Err("ADDRESSABLE class did not expose a MemTarget".to_string());
    }
    Ok(())
}

fn check_fidelity(class: &ComponentClass, config: &Value) -> Result<(), String> {
    for level in &class.fidelities {
        let platform = TestPlatform::new(class, config.clone(), *level, 1)
            .map_err(|error| format!("fidelity {}: {error}", level.name()))?;
        let actual = platform.fidelity(platform.dut_id());
        if actual != Some(*level) {
            return Err(format!(
                "requested {} but resolved {:?}",
                level.name(),
                actual
            ));
        }
    }
    let all = [
        FidelityLevel::Functional,
        FidelityLevel::Analytical,
        FidelityLevel::Loose,
        FidelityLevel::Approximate,
        FidelityLevel::CycleAccurate,
    ];
    if let Some(level) = all.iter().find(|level| !class.fidelities.contains(level)) {
        if TestPlatform::new(class, config.clone(), *level, 1).is_ok() {
            return Err(format!("undeclared fidelity {} was accepted", level.name()));
        }
    }
    Ok(())
}

fn check_multi_instance(class: &ComponentClass, config: &Value) -> Result<(), String> {
    if class.singleton {
        return match TestPlatform::new(class, config.clone(), class.default_fidelity(), 2) {
            Ok(_) => Err("singleton class realized twice in one domain".to_string()),
            Err(_) => Ok(()),
        };
    }
    let platform = TestPlatform::new(class, config.clone(), class.default_fidelity(), 2)
        .map_err(|error| format!("multi-instance realize: {error}"))?;
    if platform.dut_ids().len() != 2 {
        return Err("expected two DUT instances".to_string());
    }
    if platform.unit("dev0").is_none() || platform.unit("dev1").is_none() {
        return Err("multi-instance units are missing".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::class::{
        ComponentCategory, ComponentClass, ComponentRole, ConfidenceLevel, ModelDesc,
        ModelEvidence, ModelGuarantees,
    };
    use rhetsim_kit::conformance::CaseResult;
    use rhetsim_kit::rhetsim_core::error::OmniResult;
    use rhetsim_kit::rhetsim_core::mem::{MemAccessSize, MemTarget};
    use rhetsim_kit::rhetsim_core::metrics::{
        MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource,
    };
    use rhetsim_kit::rhetsim_core::unit::{Unit, UnitCaps, UnitId};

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

        fn caps(&self) -> UnitCaps {
            UnitCaps::ADDRESSABLE
        }

        fn as_mem_target(&self) -> Option<&dyn MemTarget> {
            Some(self)
        }

        fn metrics_source(&self) -> Option<&dyn MetricsSource> {
            Some(self)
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

        fn read(&self, _offset: u64, _size: MemAccessSize) -> OmniResult<u64> {
            Ok(0)
        }

        fn write(&self, _offset: u64, _size: MemAccessSize, _val: u64) -> OmniResult<()> {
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
            .caps(UnitCaps::ADDRESSABLE)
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
}
