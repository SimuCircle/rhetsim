//! Generic manifest realization: document to runtime platform.
//!
//! The scheduler/run loop stays in the entry crate for now; this module owns
//! the realizer call, checker wiring, executable-unit scan and scope grouping.

use rhetsim_component::{Clock, ComponentCatalog, ExecutionScopeKind, ScopeId};
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::time::{ClockDomain, HostTimeBridge, TimelineHandle};
use rhetsim_runtime::Scheduler;
use rhetsim_core::unit::{Unit, UnitCaps};
use rhetsim_manifest::{
    ComponentRegistry, FidelityRequest, ManifestDocument, Platform, Realizer,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Shared handle to a realized unit.
pub type UnitArc = Arc<Mutex<Box<dyn Unit>>>;

/// One execution scope with the units and sync buses attached to it.
pub struct BuiltScope {
    /// Scope id.
    pub id: ScopeId,
    /// Execution mode.
    pub mode: ExecutionScopeKind,
    /// Units in the scope.
    pub units: Vec<UnitArc>,
    /// Sync buses owned by the scope.
    pub sync_buses: Vec<SyncBus>,
    /// Number of executable units in the scope.
    pub exec_units: usize,
}

/// A realized platform plus the lookup/grouping data the scheduler needs.
pub struct BuiltPlatform {
    /// Realized platform graph.
    pub platform: Platform,
    /// Executable units, keyed by id and kind.
    pub exec_units: Vec<(String, String, UnitArc)>,
    /// Execution scopes in id order.
    pub scopes: Vec<BuiltScope>,
    /// Active memory checker, if any.
    pub checker: Option<Arc<MemChecker>>,
}

/// Realize a manifest document into a runtime platform.
///
/// `reserved_domains` lets the caller reserve child domains that the realizer
/// must not create itself (the DC-1 host binding uses this).
#[allow(clippy::too_many_arguments)]
pub fn build_platform(
    document: &ManifestDocument,
    manifest_dir: &Path,
    checker_mode: CheckerMode,
    timeline: Option<TimelineHandle>,
    catalog: ComponentCatalog,
    registry: Arc<ComponentRegistry>,
    reserved_domains: &[rhetsim_component::registry::DomainPath],
) -> Result<BuiltPlatform, String> {
    let mut realizer = Realizer::with_catalog_and_registry(Arc::new(catalog), registry)
        .with_clock(Clock::manual());
    if let Some(timeline) = timeline {
        realizer = realizer.with_timeline(timeline);
    }

    let mut platform = match document {
        ManifestDocument::Author(manifest) => realizer.realize_with_dir(manifest, manifest_dir),
        ManifestDocument::Expanded(expanded) => {
            if reserved_domains.is_empty() {
                realizer.realize_expanded(expanded, manifest_dir)
            } else {
                realizer.realize_expanded_reserved(expanded, manifest_dir, reserved_domains)
            }
        }
    }
    .map_err(|error| error.to_string())?;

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

    let mut exec_units = Vec::new();
    for unit in platform.executable_units() {
        let guard = unit
            .lock()
            .map_err(|_| "unit registry mutex poisoned".to_string())?;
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
                let guard = unit
                    .lock()
                    .map_err(|_| "unit registry mutex poisoned".to_string())?;
                (
                    guard.id().clone(),
                    guard.caps().contains(UnitCaps::EXECUTABLE),
                )
            };
            let scope = component_scopes
                .get(&id)
                .copied()
                .flatten()
                .or(domain_scope);
            let Some(scope) = scope else {
                if executable {
                    return Err(format!("executable unit '{}' has no execution scope", id));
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

    let scopes: Vec<BuiltScope> = scopes.into_values().collect();
    Ok(BuiltPlatform {
        platform,
        exec_units,
        scopes,
        checker,
    })
}

/// Options for the scheduler/run loop.
#[derive(Clone)]
pub struct RunOptions {
    /// Simulated time to run, in ns.
    pub run_time_ns: u64,
    /// Scheduler quantum, in ns.
    pub quantum_ns: u64,
    /// Maximum guest reboot count.
    pub max_reboots: u64,
    /// Checker mode used by the platform builder.
    pub checker_mode: CheckerMode,
    /// Optional timeline sink.
    pub timeline: Option<TimelineHandle>,
}

/// Result of a completed run.
pub struct ExecuteReport {
    /// Last realized platform.
    pub built: BuiltPlatform,
    /// Guest reboots performed.
    pub reboots: u64,
    /// Final simulated time.
    pub simulated_ns: u64,
    /// Whether the platform had executable units and ran.
    pub executed: bool,
}

/// Failure while realizing or running a platform.
#[derive(Debug)]
pub enum ExecuteError {
    /// Platform realization failed.
    Build(String),
    /// Starting an execution scope failed.
    StartScope(String),
    /// The scheduler run failed.
    Run(String),
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecuteError::Build(error) => write!(formatter, "platform build failed: {error}"),
            ExecuteError::StartScope(error) => write!(formatter, "scope start failed: {error}"),
            ExecuteError::Run(error) => write!(formatter, "simulation failed: {error}"),
        }
    }
}

impl std::error::Error for ExecuteError {}

/// Realize and run a document, including scheduler setup and guest reboots.
///
/// `build` is called on every reboot and must return a fresh platform; the
/// entry crate keeps the DC-1 adapter behind it. `on_checker` runs after every
/// completed scheduler iteration so the entry can report checker state.
pub fn execute<F>(
    options: &RunOptions,
    mut build: F,
    on_checker: &mut dyn FnMut(Option<&Arc<MemChecker>>),
) -> Result<ExecuteReport, ExecuteError>
where
    F: FnMut(CheckerMode, Option<TimelineHandle>) -> Result<BuiltPlatform, String>,
{
    let mut reboots = 0u64;
    let mut sim_now = 0u64;
    loop {
        let mut built = build(options.checker_mode, options.timeline.clone())
            .map_err(ExecuteError::Build)?;

        let always_on = built
            .platform
            .domains
            .iter()
            .filter(|domain| built.platform.is_always_on(&domain.path))
            .count();
        info!(
            target: "sched",
            "Power: {} domains, {} always_on, {} grants",
            built.platform.domains.len(),
            always_on,
            built.platform.power_grants().len()
        );

        if built.exec_units.is_empty() {
            info!(target: "sched", "No executable units found. Nothing to simulate.");
            return Ok(ExecuteReport {
                built,
                reboots,
                simulated_ns: sim_now,
                executed: false,
            });
        }

        let mut scheduler = Scheduler::new(options.quantum_ns);
        if let Some(timeline) = &options.timeline {
            scheduler.attach_timeline(Arc::clone(timeline));
        }
        for scope in &mut built.scopes {
            scheduler.add_scope(scope.id);
            for unit in &scope.units {
                scheduler.add_unit_in_scope(scope.id, Arc::clone(unit));
            }
            for bus in std::mem::take(&mut scope.sync_buses) {
                scheduler.attach_sync_bus_in_scope(scope.id, bus);
            }
        }
        scheduler.set_now_ns(sim_now);

        let scope_ids: Vec<ScopeId> = built.scopes.iter().map(|scope| scope.id).collect();
        info!(target: "sched", "Execution scopes: {}", built.scopes.len());
        info!(
            target: "sched",
            "Boundaries: {}",
            built.platform.boundaries().len()
        );
        for scope in &built.scopes {
            info!(
                target: "sched",
                "  [scope {}] mode={} units={} buses={}",
                scope.id,
                scope.mode.name(),
                scope.exec_units,
                scope.sync_buses.len()
            );
        }
        for id in &scope_ids {
            built
                .platform
                .start_scope(*id)
                .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
            scheduler
                .start_scope(*id)
                .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
        }
        for (id, kind, _) in &built.exec_units {
            info!(target: "sched", "  [exec] {id} ({kind})");
        }

        info!(
            target: "sched",
            "Running simulation for {} ns (quantum={}ns, {} executable units)",
            options.run_time_ns,
            options.quantum_ns,
            built.exec_units.len()
        );

        let host_bridge = options
            .timeline
            .as_ref()
            .map(|_| HostTimeBridge::new(scheduler.now_ns()));

        match scheduler.run_default(options.run_time_ns) {
            Ok(stats) => {
                info!(target: "sched", "Simulation complete:");
                info!(target: "sched", "  Quanta executed: {}", stats.quanta_executed);
                info!(target: "sched", "  Total ns elapsed: {}", stats.total_ns_elapsed);
                if let (Some(timeline), Some(bridge)) = (&options.timeline, &host_bridge) {
                    let (host_ns, sim_ns) = bridge.observe();
                    if let Ok(mut timeline) = timeline.lock() {
                        let _ = timeline.record_observed_domain_sample(
                            sim_ns,
                            ClockDomain::KvmHost,
                            sim_ns,
                            "kvm.host_sample",
                            format!("host_elapsed_ns={host_ns} sim_ns={sim_ns}"),
                        );
                    }
                }
            }
            Err(error) => {
                on_checker(built.checker.as_ref());
                return Err(ExecuteError::Run(error.to_string()));
            }
        }
        on_checker(built.checker.as_ref());

        for id in &scope_ids {
            let _ = built.platform.stop_scope(*id);
            let _ = scheduler.stop_scope(*id);
        }
        let reset = built.exec_units.iter().any(|(_, _, unit)| {
            unit.lock()
                .map(|unit| unit.reset_requested())
                .unwrap_or(false)
        });
        sim_now = scheduler.now_ns();
        if !reset {
            return Ok(ExecuteReport {
                built,
                reboots,
                simulated_ns: sim_now,
                executed: true,
            });
        }
        if reboots >= options.max_reboots {
            warn!(
                target: "sched",
                "guest reset requested but --max-reboots ({}) is exhausted",
                options.max_reboots
            );
            return Ok(ExecuteReport {
                built,
                reboots,
                simulated_ns: sim_now,
                executed: true,
            });
        }
        reboots += 1;
        info!(
            target: "sched",
            "guest reset: rebooting ({reboots}/{})",
            options.max_reboots
        );
        if let Some(timeline) = &options.timeline {
            if let Ok(mut timeline) = timeline.lock() {
                timeline.record(
                    scheduler.now_ns(),
                    ClockDomain::Sim,
                    "sched.reboot",
                    format!("reboot={reboots}/{}", options.max_reboots),
                );
            }
        }
        drop(scheduler);
    }
}
