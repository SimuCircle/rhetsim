//! Platform realization from manifest documents.

use super::hotplug::build_hotplug;
use super::{BuiltPlatform, BuiltScope};
use crate::cross_model::{CanonicalEventRecorder, FanoutTraceSink};
use crate::metrics::collect_unit_models;
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingBridge};
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::error::OrchestrationError;
use rhetsim_core::sync::{MutexExt, RwLockExt};
use rhetsim_core::time::{ClockDomain, TimelineHandle};
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::TraceSink;
use rhetsim_kit::{shared_catalog, Clock, ComponentCatalog, ExecutionScopeKind, ScopeId};
use rhetsim_manifest::{FidelityRequest, ManifestDocument};
use rhetsim_realizer::Realizer;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Forwards component MMIO/IRQ trace events into the canonical timeline.
struct TimelineTraceSink {
    timeline: TimelineHandle,
}

impl TraceSink for TimelineTraceSink {
    fn emit(&self, event: rhetsim_kit::TraceEvent) {
        let kind = match event.category.as_str() {
            "mmio" => "mmio.event",
            "irq" | "plic" | "clint" => "irq.event",
            _ => return,
        };
        {
            let mut timeline = self.timeline.lock_or_recover();
            let time_ns = timeline.last_time_ns();
            timeline.record(
                time_ns,
                ClockDomain::Sim,
                kind,
                format!(
                    "target={} category={} {}",
                    event.target, event.category, event.message
                ),
            );
        }
    }
}

/// Realize a manifest document into a runtime platform.
pub fn build_platform(
    document: &ManifestDocument,
    manifest_dir: &Path,
    checker_mode: CheckerMode,
    timeline: Option<TimelineHandle>,
    catalog: ComponentCatalog,
    canonical: Option<Arc<CanonicalEventRecorder>>,
    memory_override: Option<u64>,
) -> Result<BuiltPlatform, OrchestrationError> {
    let catalog = shared_catalog(catalog);
    let snapshot = Arc::new(catalog.read_or_recover().clone());
    let timeline_for_scopes = timeline.clone();
    let timeline_for_hotplug = timeline.clone();
    let clock = Clock::manual();
    let mut realizer = Realizer::with_catalog(Arc::clone(&snapshot))
        .with_clock(clock.clone())
        .with_memory_override(memory_override);
    let mut trace_sinks: Vec<Arc<dyn TraceSink>> = Vec::new();
    if let Some(recorder) = &canonical {
        trace_sinks.push(Arc::clone(recorder) as Arc<dyn TraceSink>);
    }
    if let Some(timeline) = timeline.clone() {
        trace_sinks.push(Arc::new(TimelineTraceSink { timeline }) as Arc<dyn TraceSink>);
    }
    if !trace_sinks.is_empty() {
        realizer = realizer.with_trace_sink(Arc::new(FanoutTraceSink::new(trace_sinks)));
    }
    if let Some(timeline) = timeline {
        realizer = realizer.with_timeline(timeline);
    }

    let mut platform = match document {
        ManifestDocument::Author(manifest) => {
            let validator = rhetsim_manifest::Validator::new();
            let report = validator
                .validate_with_catalog(manifest, snapshot.as_ref())
                .map_err(|error| OrchestrationError::build(error.to_string()))?;
            if !report.is_ok() {
                return Err(OrchestrationError::build(report.errors.join("; ")));
            }
            let expanded = rhetsim_manifest::Expander::new()
                .expand_with_catalog(manifest, snapshot.as_ref())
                .map_err(|error| OrchestrationError::build(error.to_string()))?;
            realizer.realize_expanded_author(&expanded, manifest_dir, manifest)
        }
        ManifestDocument::Expanded(expanded) => realizer.realize_expanded(expanded, manifest_dir),
    }
    .map_err(|error| OrchestrationError::build(error.to_string()))?;
    let unit_models = collect_unit_models(&platform, &snapshot);

    let checker = if checker_mode == CheckerMode::Off {
        None
    } else {
        Some(Arc::new(MemChecker::new(checker_mode)))
    };
    if let Some(checker) = &checker {
        for domain in &mut platform.domains {
            for bus in domain.buses.mem_buses.values() {
                bus.set_checker(Arc::clone(checker) as Arc<dyn Checker>);
            }
        }
        for boundary in &mut platform.boundaries {
            boundary.set_checker(Arc::clone(checker) as Arc<dyn Checker>);
        }
    }

    for warning in &platform.warnings {
        warn!(target: "platform", "{warning}");
    }
    for (id, actual) in &platform.fidelity {
        let requested = platform
            .requested_fidelity
            .get(id)
            .and_then(|request| *request)
            .map(FidelityRequest::name)
            .unwrap_or("default");
        info!(
            target: "platform",
            "fidelity {id}: requested={requested} actual={}",
            actual.name()
        );
    }

    let exit_sinks =
        crate::free_running::collect_platform_exit_sinks(&platform, Some(snapshot.as_ref()));
    let (free_running, free_running_lifecycles) = crate::free_running::build_domain_scopes(
        &mut platform,
        &snapshot,
        manifest_dir,
        timeline_for_scopes,
    )
    .map_err(OrchestrationError::build)?;

    let mut exec_units = Vec::new();
    for unit in platform.executable_units() {
        let guard = unit.lock_or_recover();
        let id = guard.id().as_str().to_string();
        let kind = guard.kind().to_string();
        drop(guard);
        exec_units.push((id, kind, Arc::clone(&unit)));
    }

    let component_scopes: BTreeMap<rhetsim_core::unit::UnitId, Option<ScopeId>> = platform
        .domains
        .iter()
        .flat_map(|domain| domain.components.iter())
        .map(|component| (component.id.clone(), component.execution.scope))
        .collect();
    let mut scopes: BTreeMap<ScopeId, BuiltScope> = platform
        .scopes
        .iter()
        .map(|scope| {
            (
                scope.id(),
                BuiltScope {
                    id: scope.id(),
                    mode: scope.mode(),
                    units: Vec::new(),
                    sync_buses: Vec::new(),
                    exec_units: 0,
                },
            )
        })
        .collect();

    for domain in &mut platform.domains {
        let domain_scope = domain.execution.scope;
        let mut sync_buses: Vec<SyncBus> = std::mem::take(&mut domain.buses.sync_buses)
            .into_values()
            .collect();
        sync_buses.sort_by(|left, right| left.id.cmp(&right.id));
        if let Some(scope) = domain_scope {
            if let Some(group) = scopes.get_mut(&scope) {
                group.sync_buses.extend(sync_buses);
            }
        }
        for unit in domain.units.inner().all_units() {
            let (id, executable) = {
                let guard = unit.lock_or_recover();
                (
                    guard.id().clone(),
                    UnitCaps::of(&**guard).contains(UnitCaps::EXECUTABLE),
                )
            };
            let scope = component_scopes
                .get(&id)
                .copied()
                .flatten()
                .or(domain_scope);
            let Some(scope) = scope else {
                if executable {
                    return Err(OrchestrationError::build(format!(
                        "executable unit '{}' has no execution scope",
                        id
                    )));
                }
                continue;
            };
            let group = scopes.get_mut(&scope).ok_or_else(|| {
                format!("executable unit '{}' references missing scope {scope}", id)
            })?;
            group.units.push(unit);
            if executable {
                group.exec_units += 1;
            }
        }
    }

    // Boundary fabric QoS adapters participate as timed units in the owning
    // non-free-running scope, so the scheduler's auto SyncBus advances them
    // and their deadlines enter the event-driven run loop.
    for boundary in platform.boundaries() {
        let Some(adapter) = boundary.qos_ops().and_then(|ops| ops.timed_qos()) else {
            continue;
        };
        let scope_id = boundary.sides().iter().find_map(|side| {
            platform
                .domain(&side.domain)
                .and_then(|domain| domain.execution.scope)
                .filter(|scope_id| {
                    scopes
                        .get(scope_id)
                        .is_some_and(|scope| scope.mode != ExecutionScopeKind::FreeRunning)
                })
        });
        let Some(scope_id) = scope_id else {
            continue;
        };
        if let Some(scope) = scopes.get_mut(&scope_id) {
            let bridge = TimingBridge::new(
                UnitId::new(format!("__fabric_qos_{}", boundary.id())),
                "fabric-qos",
                Arc::clone(&adapter) as Arc<dyn SharedTimingModel>,
            );
            scope
                .units
                .push(Arc::new(Mutex::new(Box::new(bridge) as Box<dyn Unit>)));
        }
    }
    let scopes: Vec<BuiltScope> = scopes.into_values().collect();
    let (hotplug, hotplug_host) = build_hotplug(
        &mut platform,
        &catalog,
        manifest_dir,
        clock.clone(),
        timeline_for_hotplug,
    )?;
    let hotplug_initial = hotplug
        .as_ref()
        .map(|controller| controller.snapshot().slots);
    let has_free_running = !free_running.is_empty();
    Ok(BuiltPlatform {
        clock,
        platform,
        catalog,
        hotplug,
        hotplug_host,
        hotplug_initial,
        hotplug_history: Vec::new(),
        exec_units,
        scopes,
        checker,
        checker_mode,
        unit_models,
        has_free_running,
        free_running,
        free_running_lifecycles,
        exit_sinks,
        hooks: None,
    })
}
