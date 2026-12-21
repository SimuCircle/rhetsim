//! Runtime cross-model observation collection for A2 multi-pass runs.
//!
//! A `--cross-model` run executes the same workload once per fidelity level
//! and compares the collected [`CrossModelObservation`]s afterwards with the
//! shared A2 rules. This module owns the runtime side: canonical event
//! recording (translated from component trace categories), observation
//! assembly from realized platform state and the final checker-bundle merge.

use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::checker::{Checker, Violation};
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::conformance::{CanonicalEvent, CrossModelObservation};
use rhetsim_kit::{ComponentCatalog, TraceEvent, TraceSink};
use rhetsim_realizer::Platform;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One recorded canonical event plus its emitting unit, when known.
#[derive(Debug, Clone)]
struct RecordedCanonicalEvent {
    unit: Option<String>,
    event: CanonicalEvent,
}

/// Runtime canonical-event recorder.
///
/// Component trace events in the canonical categories (`dma`, `mmio`,
/// `irq`/`plic`/`clint`) are translated into A2 canonical events. Accelerator
/// components emit `dma` completion events, which form the cross-model IO
/// contract for functional vs performance comparisons. Events emitted through
/// `ComponentBuildCtx::trace` carry the qualified unit id, allowing the
/// runtime collector to scope the sequence to one unit.
pub struct CanonicalEventRecorder {
    events: Mutex<Vec<RecordedCanonicalEvent>>,
}

impl std::fmt::Debug for CanonicalEventRecorder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CanonicalEventRecorder")
            .field("events", &self.len())
            .finish()
    }
}

impl Default for CanonicalEventRecorder {
    fn default() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }
}

impl CanonicalEventRecorder {
    /// Create an empty recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// All canonical events recorded so far, in order.
    pub fn events(&self) -> Vec<CanonicalEvent> {
        self.events
            .lock_or_recover()
            .iter()
            .map(|recorded| recorded.event.clone())
            .collect()
    }

    /// Canonical events emitted by one qualified unit, in order.
    pub fn events_for_unit(&self, unit: &str) -> Vec<CanonicalEvent> {
        self.events
            .lock_or_recover()
            .iter()
            .filter(|recorded| recorded.unit.as_deref() == Some(unit))
            .map(|recorded| recorded.event.clone())
            .collect()
    }

    /// Number of recorded events.
    pub fn len(&self) -> usize {
        self.events.lock_or_recover().len()
    }

    /// Whether nothing has been recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl TraceSink for CanonicalEventRecorder {
    fn emit(&self, event: TraceEvent) {
        let canonical = match event.category.as_str() {
            "dma" => Some(CanonicalEvent::dma(
                event.target.clone(),
                event.message.clone(),
            )),
            "mmio" => Some(CanonicalEvent::mmio(
                event.target.clone(),
                event.message.clone(),
            )),
            "irq" | "plic" | "clint" => Some(CanonicalEvent::irq(
                event.target.clone(),
                event.message.clone(),
            )),
            _ => None,
        };
        if let Some(record) = canonical {
            self.events.lock_or_recover().push(RecordedCanonicalEvent {
                unit: event.unit,
                event: record,
            });
        }
    }
}

/// Fan-out trace sink: canonical recorder plus the optional timeline sink.
pub struct FanoutTraceSink {
    sinks: Vec<Arc<dyn TraceSink>>,
}

impl FanoutTraceSink {
    /// Create a fan-out over the given sinks.
    pub fn new(sinks: Vec<Arc<dyn TraceSink>>) -> Self {
        Self { sinks }
    }
}

impl TraceSink for FanoutTraceSink {
    fn emit(&self, event: TraceEvent) {
        for sink in &self.sinks {
            sink.emit(event.clone());
        }
    }
}

struct CollectedUnitMetrics {
    invariant_metrics: BTreeMap<String, u64>,
    metrics: BTreeMap<String, u64>,
}

/// Assemble one pass's per-unit cross-model observations from realized platform
/// state.
///
/// Only realized units whose class declares multiple fidelity levels and whose
/// resolved fidelity equals this pass's `fidelity` produce observations.
/// Model guarantees and tolerances come from the resolved `ModelDesc` for this
/// unit; metric maps are never flattened across units.
pub fn collect_cross_model_observations(
    platform: &Platform,
    catalog: &ComponentCatalog,
    fidelity: FidelityLevel,
    deterministic: bool,
    recorder: &CanonicalEventRecorder,
) -> Vec<CrossModelObservation> {
    let mut metrics_by_unit: BTreeMap<String, CollectedUnitMetrics> = BTreeMap::new();
    for domain in &platform.domains {
        for unit in domain.units.inner().all_units() {
            let guard = unit.lock_or_recover();
            let Some(source) = guard.capability::<rhetsim_kit::unit::MetricsSourceCapability>()
            else {
                continue;
            };
            let invariant: BTreeMap<&'static str, bool> = source
                .metric_descs()
                .iter()
                .map(|desc| (desc.name, desc.invariant))
                .collect();
            let mut invariant_metrics = BTreeMap::new();
            let mut metrics = BTreeMap::new();
            for sample in source.sample_metrics() {
                metrics.insert(sample.name.to_string(), sample.value);
                if invariant.get(sample.name).copied().unwrap_or(false) {
                    invariant_metrics.insert(sample.name.to_string(), sample.value);
                }
            }
            metrics_by_unit.insert(
                guard.id().as_str().to_string(),
                CollectedUnitMetrics {
                    invariant_metrics,
                    metrics,
                },
            );
        }
    }

    let mut observations = Vec::new();
    for domain in &platform.domains {
        for component in &domain.components {
            let Some(class) = catalog.get(&component.class_kind) else {
                continue;
            };
            if class.fidelities.len() <= 1 {
                continue;
            }
            let actual = platform
                .fidelity
                .get(component.id.as_str())
                .copied()
                .unwrap_or(fidelity);
            if actual != fidelity {
                continue;
            }
            let unit_id = component.id.to_string();
            let model = class.model_for(actual);
            let (model_name, io_contract, preserves_invariant_metrics, tolerances) = match model {
                Some(model) => (
                    model.name.clone(),
                    model.guarantees.io_contract,
                    model.guarantees.preserves_invariant_metrics,
                    model.tolerances.clone(),
                ),
                None => (actual.name().to_string(), true, true, Vec::new()),
            };
            let collected = metrics_by_unit
                .remove(&unit_id)
                .unwrap_or(CollectedUnitMetrics {
                    invariant_metrics: BTreeMap::new(),
                    metrics: BTreeMap::new(),
                });
            observations.push(CrossModelObservation {
                unit: unit_id.clone(),
                model: model_name,
                io_contract,
                preserves_invariant_metrics,
                canonical_events_comparable: deterministic,
                canonical_events: recorder.events_for_unit(&unit_id),
                invariant_metrics: collected.invariant_metrics,
                metrics: collected.metrics,
                tolerances,
            });
        }
    }
    observations
}

/// Memory-access checker violations recorded by one realized run.
pub fn built_mem_violations(platform: &crate::execute::BuiltPlatform) -> Vec<Violation> {
    platform
        .checker
        .as_ref()
        .map(|checker| checker.violations())
        .unwrap_or_default()
}

/// One fidelity pass's metrics evidence snapshot.
#[derive(Debug, Clone)]
pub struct CrossModelPassEvidence {
    /// Zero-based pass index.
    pub pass_index: usize,
    /// Fidelity level run by this pass.
    pub fidelity: FidelityLevel,
    /// Metrics snapshot collected after this pass.
    pub metrics: crate::metrics::MetricsBundle,
}

/// Write the merged cross-model evidence bundle under `root`.
///
/// `checker.json` carries the merged `cross_model` summary and violations.
/// The root `metrics.json` keeps the first pass for compatibility, and every
/// pass also gets its own `metrics-pass-<n>-<fidelity>.json` snapshot.
pub fn write_cross_model_evidence(
    root: &Path,
    checker: &crate::checker::CheckerBundle,
    passes: &[CrossModelPassEvidence],
) -> Result<PathBuf, String> {
    let run_dir = crate::run_dir::RunDir::new(root);
    run_dir
        .ensure()
        .map_err(|error| format!("create run dir: {error}"))?;
    run_dir
        .write_checker(&checker.to_json_pretty())
        .map_err(|error| format!("write checker: {error}"))?;
    let first = passes
        .first()
        .map(|pass| pass.metrics.clone())
        .unwrap_or_else(crate::metrics::MetricsBundle::empty);
    run_dir
        .write_metrics(&first.to_json_pretty())
        .map_err(|error| format!("write metrics: {error}"))?;
    for pass in passes {
        let name = format!(
            "metrics-pass-{}-{}.json",
            pass.pass_index + 1,
            pass.fidelity.name()
        );
        run_dir
            .write_metrics_named(&name, &pass.metrics.to_json_pretty())
            .map_err(|error| format!("write {name}: {error}"))?;
    }
    Ok(run_dir.root().to_path_buf())
}

/// Metrics snapshot of one realized run (the first pass is canonical for the
/// cross-model evidence bundle).
pub fn built_metrics_bundle(
    platform: &crate::execute::BuiltPlatform,
) -> crate::metrics::MetricsBundle {
    crate::metrics::collect_metrics(&platform.platform, &platform.unit_models)
}
