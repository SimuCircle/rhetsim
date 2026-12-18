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

/// Runtime canonical-event recorder.
///
/// Component trace events in the canonical categories (`dma`, `mmio`,
/// `irq`/`plic`/`clint`) are translated into A2 canonical events. Accelerator
/// components emit `dma` completion events, which form the cross-model IO
/// contract for functional vs performance comparisons.
pub struct CanonicalEventRecorder {
    events: Mutex<Vec<CanonicalEvent>>,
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
        self.events.lock_or_recover().clone()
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
            self.events.lock_or_recover().push(record);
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

/// Assemble one pass's cross-model observation from realized platform state.
///
/// `fidelity` names the fidelity level every multi-fidelity unit used in this
/// pass; the observation carries the canonical event sequence, the invariant
/// metric values and the per-model tolerance envelopes declared by the
/// classes.
pub fn collect_cross_model_observation(
    platform: &Platform,
    catalog: &ComponentCatalog,
    fidelity: FidelityLevel,
    recorder: &CanonicalEventRecorder,
) -> CrossModelObservation {
    let mut invariant_metrics: BTreeMap<String, u64> = BTreeMap::new();
    let mut metrics: BTreeMap<String, u64> = BTreeMap::new();
    let mut tolerances = Vec::new();
    let mut model_name: Option<String> = None;
    for domain in &platform.domains {
        for unit in domain.units.inner().all_units() {
            let guard = unit.lock_or_recover();
            let Some(source) = guard.metrics_source() else {
                continue;
            };
            let invariant: BTreeMap<&'static str, bool> = source
                .metric_descs()
                .iter()
                .map(|desc| (desc.name, desc.invariant))
                .collect();
            for sample in source.sample_metrics() {
                metrics.insert(sample.name.to_string(), sample.value);
                if invariant.get(sample.name).copied().unwrap_or(false) {
                    invariant_metrics.insert(sample.name.to_string(), sample.value);
                }
            }
            if let Some(class) = catalog.get(guard.kind()) {
                if let Some(model) = class.models.iter().find(|model| model.fidelity == fidelity) {
                    model_name.get_or_insert_with(|| model.name.clone());
                    tolerances.extend(model.tolerances.iter().cloned());
                }
            }
        }
    }
    CrossModelObservation {
        model: model_name.unwrap_or_else(|| fidelity.name().to_string()),
        io_contract: true,
        preserves_invariant_metrics: true,
        canonical_events: recorder.events(),
        invariant_metrics,
        metrics,
        tolerances,
    }
}

/// Memory-access checker violations recorded by one realized run.
pub fn built_mem_violations(platform: &crate::execute::BuiltPlatform) -> Vec<Violation> {
    platform
        .checker
        .as_ref()
        .map(|checker| checker.violations())
        .unwrap_or_default()
}

/// Write the merged cross-model evidence bundle (`checker.json` with the
/// `cross_model` summary plus the first pass's `metrics.json`) under `root`.
pub fn write_cross_model_evidence(
    root: &Path,
    checker: &crate::checker::CheckerBundle,
    metrics: &crate::metrics::MetricsBundle,
) -> Result<PathBuf, String> {
    let run_dir = crate::run_dir::RunDir::new(root);
    run_dir
        .ensure()
        .map_err(|error| format!("create run dir: {error}"))?;
    run_dir
        .write_checker(&checker.to_json_pretty())
        .map_err(|error| format!("write checker: {error}"))?;
    run_dir
        .write_metrics(&metrics.to_json_pretty())
        .map_err(|error| format!("write metrics: {error}"))?;
    Ok(run_dir.root().to_path_buf())
}

/// Metrics snapshot of one realized run (the first pass is canonical for the
/// cross-model evidence bundle).
pub fn built_metrics_bundle(
    platform: &crate::execute::BuiltPlatform,
) -> crate::metrics::MetricsBundle {
    crate::metrics::collect_metrics(&platform.platform, &platform.unit_models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::conformance::CanonicalEventKind;

    #[test]
    fn recorder_translates_canonical_categories_only() {
        let recorder = CanonicalEventRecorder::new();
        let sink: &dyn TraceSink = &recorder;
        sink.emit(TraceEvent {
            target: "kpu0".to_string(),
            category: "dma".to_string(),
            message: "complete job=1".to_string(),
        });
        sink.emit(TraceEvent {
            target: "plic0".to_string(),
            category: "irq".to_string(),
            message: "raise 1".to_string(),
        });
        sink.emit(TraceEvent {
            target: "kpu0".to_string(),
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
            category: "dma".to_string(),
            message: "complete job=1".to_string(),
        });
        assert_eq!(first.events().len(), 1);
        assert_eq!(second.events().len(), 1);
        assert_eq!(second.events()[0].kind, CanonicalEventKind::Dma);
    }
}
