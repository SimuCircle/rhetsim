//! Generic manifest realization and execution.
//!
//! This module owns the realizer call, checker wiring, executable-unit scan,
//! scope grouping, the scheduler run loop, the document route dispatcher
//! shared by quick and manifest sources, and the scheduler-backed
//! [`SessionRuntime`] used by incremental session execution.

use crate::checker::CheckerBundle;
use crate::cross_model::{CanonicalEventRecorder, FanoutTraceSink};
use crate::metrics::{collect_metrics, collect_unit_models, MetricsBundle, UnitModelInfo};
use crate::session::{DomainSummary, RuntimeSummary, ScopeSummary, SessionRuntime};
use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingBridge};
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::host::{ExitKind, ExitRequest, ShutdownSink};
use rhetsim_core::mem::MemAttrs;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{ClockDomain, HostTimeBridge, TimelineHandle};
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_hotplug::{
    HotplugController, HotplugSnapshot, SlotChildFactory, SlotCompletion, SlotRealizeEnv,
    SlotRequest, SlotSubmit, SlotTemplateSpec,
};
use rhetsim_kit::TraceSink;
use rhetsim_kit::{
    Clock, ComponentBuildCtx, ComponentCatalog, ComponentFactory, DomainPath, ExecutionScopeKind,
    ExecutionScopeState, ScopeId,
};
use rhetsim_manifest::{FidelityRequest, ManifestDocument, SlotTemplateDesc};
use rhetsim_pci::{PciEcamTarget, PciHost, PciMmioTarget};
use rhetsim_realizer::{Platform, Realizer};
use rhetsim_runtime::{FreeRunningLifecycle, FreeRunningScope, Scheduler};
use std::collections::{BTreeMap, BTreeSet};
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

pub fn replayable_from_parts(
    scope_modes: impl Iterator<Item = ExecutionScopeKind>,
    has_free_running: bool,
    has_kvm_backend: bool,
    has_non_deterministic_model: bool,
) -> bool {
    let all_deterministic = scope_modes
        .into_iter()
        .all(|mode| mode == ExecutionScopeKind::Deterministic);
    all_deterministic && !has_free_running && !has_kvm_backend && !has_non_deterministic_model
}

impl BuiltPlatform {
    /// Shutdown sinks discovered in `path` before execution units were
    /// consumed by scopes/adapters.
    pub fn shutdown_sinks_for(&self, path: &DomainPath) -> &[Arc<dyn ShutdownSink>] {
        self.exit_sinks
            .iter()
            .find(|(domain, _)| domain == path)
            .map(|(_, sinks)| sinks.as_slice())
            .unwrap_or(&[])
    }

    /// Poll all domain shutdown sinks and consume the first pending request.
    pub fn take_exit_request(&self) -> Option<ExitRequest> {
        for (_, sinks) in &self.exit_sinks {
            for sink in sinks {
                if let Some(request) = sink.take_exit_request() {
                    return Some(request);
                }
            }
        }
        None
    }

    /// Whether this realized platform can be replayed deterministically.
    ///
    /// A run is replayable only when every realized scope is deterministic,
    /// no free-running/MTTCG scope was attached by the boot path, no unit
    /// selected the KVM backend, and no declared model reports itself as
    /// non-deterministic.
    pub fn is_replayable(&self) -> bool {
        let kvm_backend = self
            .platform
            .expanded
            .domains
            .iter()
            .flat_map(|domain| domain.units.iter())
            .any(|unit| unit.backend == rhetsim_core::backend::execution::BackendKind::Kvm);
        let non_deterministic_model = self
            .unit_models
            .values()
            .any(|info| info.model.is_some() && !info.deterministic);
        replayable_from_parts(
            self.scopes.iter().map(|scope| scope.mode),
            !self.free_running.is_empty(),
            kvm_backend,
            non_deterministic_model,
        )
    }

    /// Mediate guest slot-control requests and advance the hotplug
    /// controller by one deterministic step.
    pub fn hotplug_step(&mut self) -> Vec<SlotCompletion> {
        let BuiltPlatform {
            hotplug,
            hotplug_host,
            platform,
            ..
        } = self;
        let Some(controller) = hotplug.as_mut() else {
            return Vec::new();
        };
        let mut host_guard = hotplug_host.as_ref().map(|host| host.lock_or_recover());
        let mut irq_router = IrqRouter::new();
        let registry = UnitRegistry::new();
        let completions = {
            let mut env = SlotRealizeEnv {
                irq_router: &mut irq_router,
                registry: &registry,
                host: host_guard
                    .as_deref_mut()
                    .map(|guard| guard as &mut dyn std::any::Any),
                world_map: platform
                    .world_map
                    .iter()
                    .map(|(path, world)| (path.as_str().to_string(), *world))
                    .collect(),
            };
            controller.step(&mut env)
        };
        if let Some(host) = host_guard.as_deref_mut() {
            for request in host.take_guest_slot_requests() {
                let Some(slot) = controller.slot_for_bdf(request.bdf).map(str::to_string) else {
                    continue;
                };
                let action = match request.action {
                    rhetsim_pci::GuestSlotAction::PowerOn => rhetsim_hotplug::SlotAction::PowerOn,
                    rhetsim_pci::GuestSlotAction::PowerOff => rhetsim_hotplug::SlotAction::PowerOff,
                    rhetsim_pci::GuestSlotAction::Attention { asserted } => {
                        rhetsim_hotplug::SlotAction::Attention { asserted }
                    }
                };
                let _ = controller.submit_guest(&slot, action);
            }
        }
        completions
    }
}

/// Runtime context handed to platform hooks between quanta.
pub struct RuntimeContext<'a> {
    /// The realized platform being driven.
    pub built: &'a mut BuiltPlatform,
    /// The scheduler driving it.
    pub scheduler: &'a mut Scheduler,
}

/// Platform-level run hooks invoked by the scheduler loop.
///
/// The composition root installs one for boot platforms (console, scripted
/// input, power control, boot sequence, hotplug slots); plain platform runs
/// leave it unset and keep the generic scheduler behavior.
pub trait PlatformHooks {
    /// Start the run: apply initial power states and run any boot sequence.
    fn start(&mut self, _ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        Ok(())
    }

    /// Service platform work at a scheduler step boundary.
    fn after_quantum(&mut self, _ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        Ok(())
    }

    /// Finalize the run (summaries, reports, dumps) after the last quantum.
    fn finish(&mut self, _ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        Ok(())
    }

    /// Whether the platform requested a guest reboot.
    fn reset_requested(&mut self, _built: &BuiltPlatform) -> bool {
        false
    }
}

/// A realized platform plus the lookup/grouping data the scheduler needs.
pub struct BuiltPlatform {
    /// Realized platform graph.
    pub platform: Platform,
    /// Container-owned hotplug slots, when the manifest declares any.
    pub hotplug: Option<HotplugController>,
    /// Shared PCI host backing domain-bound slots, when declared.
    pub hotplug_host: Option<Arc<Mutex<PciHost>>>,
    /// Executable units, keyed by id and kind.
    pub exec_units: Vec<(String, String, UnitArc)>,
    /// Execution scopes in id order.
    pub scopes: Vec<BuiltScope>,
    /// Active memory checker, if any.
    pub checker: Option<Arc<MemChecker>>,
    /// Effective checker mode used to build the platform.
    pub checker_mode: CheckerMode,
    /// Resolved model metadata keyed by qualified unit id.
    pub unit_models: BTreeMap<String, UnitModelInfo>,
    /// Free-running scope specs to attach to the scheduler, keyed by scope.
    pub free_running: Vec<(ScopeId, FreeRunningScope)>,
    /// Power lifecycle hooks for free-running scopes.
    pub free_running_lifecycles: BTreeMap<ScopeId, Arc<dyn FreeRunningLifecycle>>,
    /// Shutdown sinks per domain, snapshotted before units are consumed.
    pub exit_sinks: Vec<(DomainPath, Vec<Arc<dyn ShutdownSink>>)>,
    /// Optional platform run hooks (boot services).
    pub hooks: Option<Box<dyn PlatformHooks>>,
}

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
#[allow(clippy::too_many_arguments)]
pub fn build_platform(
    document: &ManifestDocument,
    manifest_dir: &Path,
    checker_mode: CheckerMode,
    timeline: Option<TimelineHandle>,
    catalog: ComponentCatalog,
    canonical: Option<Arc<CanonicalEventRecorder>>,
    memory_override: Option<u64>,
) -> Result<BuiltPlatform, String> {
    let catalog = Arc::new(catalog);
    let timeline_for_scopes = timeline.clone();
    let mut realizer = Realizer::with_catalog(Arc::clone(&catalog))
        .with_clock(Clock::manual())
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
                .validate_with_catalog(manifest, &catalog)
                .map_err(|error| error.to_string())?;
            if !report.is_ok() {
                return Err(report.errors.join("; "));
            }
            let expanded = rhetsim_manifest::Expander::new()
                .expand_with_catalog(manifest, &catalog)
                .map_err(|error| error.to_string())?;
            realizer.realize_expanded_author(&expanded, manifest_dir, manifest)
        }
        ManifestDocument::Expanded(expanded) => realizer.realize_expanded(expanded, manifest_dir),
    }
    .map_err(|error| error.to_string())?;
    let unit_models = collect_unit_models(&platform, &catalog);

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

    let exit_sinks = crate::free_running::collect_platform_exit_sinks(&platform, Some(&catalog));
    let (free_running, free_running_lifecycles) = crate::free_running::build_domain_scopes(
        &mut platform,
        &catalog,
        manifest_dir,
        timeline_for_scopes,
    )?;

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

    // Boundary fabric QoS adapters participate as timed units in the owning
    // non-free-running scope, so the scheduler's auto SyncBus advances them
    // and their deadlines enter the event-driven run loop.
    for boundary in platform.boundaries() {
        let Some(adapter) = boundary.timed_qos() else {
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
    let (hotplug, hotplug_host) = build_hotplug(&platform, &catalog, manifest_dir)?;
    Ok(BuiltPlatform {
        platform,
        hotplug,
        hotplug_host,
        exec_units,
        scopes,
        checker,
        checker_mode,
        unit_models,
        free_running,
        free_running_lifecycles,
        exit_sinks,
        hooks: None,
    })
}

type HotplugParts = (Option<HotplugController>, Option<Arc<Mutex<PciHost>>>);

const SLOT_PCI_ECAM_BASE: u64 = 0x3000_0000;
const SLOT_PCI_ECAM_SIZE: u64 = 0x0100_0000;
const SLOT_PCI_MMIO_BASE: u64 = 0x4000_0000;
const SLOT_PCI_MMIO_SIZE: u64 = 0x4000_0000;

fn slot_domain_path(platform: &Platform, name: &str) -> Option<String> {
    platform
        .domains
        .iter()
        .find(|domain| {
            domain.path.as_str() == name || domain.path.as_str().rsplit('.').next() == Some(name)
        })
        .map(|domain| domain.path.as_str().to_string())
}

fn build_hotplug(
    platform: &Platform,
    catalog: &Arc<ComponentCatalog>,
    manifest_dir: &Path,
) -> Result<HotplugParts, String> {
    let expanded = &platform.expanded;
    if expanded.slots.is_empty() {
        return Ok((None, None));
    }
    let templates: BTreeMap<String, SlotTemplateDesc> = expanded
        .slot_templates
        .iter()
        .map(|template| (template.id.clone(), template.clone()))
        .collect();
    let template_specs: Vec<SlotTemplateSpec> = expanded
        .slot_templates
        .iter()
        .map(|template| SlotTemplateSpec {
            id: template.id.clone(),
            kind: template.kind.clone(),
        })
        .collect();

    let bound = expanded.slots.iter().any(|slot| slot.domain.is_some());
    let host =
        if bound {
            // Boot documents inject a `pci0` bus-pci unit whose host owns the
            // static ECAM/MMIO windows; reuse that host so slots and boot devices
            // share one root complex (IRQ routing and windows stay consistent).
            let existing = rhetsim_pci::find_any_pci_host(&platform.services);
            Some(existing.unwrap_or_else(|| {
                Arc::new(Mutex::new(PciHost::with_ecam_base(SLOT_PCI_ECAM_BASE)))
            }))
        } else {
            None
        };
    let mut slot_buses: BTreeMap<String, Arc<MemBus>> = BTreeMap::new();
    let mut mapped_domains: BTreeSet<String> = BTreeSet::new();
    if let Some(host) = &host {
        let mut pci = host.lock_or_recover();
        for slot in &expanded.slots {
            let Some(domain_name) = &slot.domain else {
                continue;
            };
            let Some(domain_path) = slot_domain_path(platform, domain_name) else {
                return Err(format!(
                    "slot '{}' references unknown domain '{domain_name}'",
                    slot.id
                ));
            };
            let domain = platform
                .domains
                .iter()
                .find(|domain| domain.path.as_str() == domain_path)
                .ok_or_else(|| format!("slot '{}' domain disappeared", slot.id))?;
            if domain.buses.mem_buses.len() != 1 {
                return Err(format!(
                    "slot '{}' domain '{}' must declare exactly one memory bus (found {})",
                    slot.id,
                    domain_path,
                    domain.buses.mem_buses.len()
                ));
            }
            let bus = domain
                .buses
                .mem_buses
                .values()
                .next()
                .cloned()
                .expect("one memory bus");
            slot_buses.insert(slot.id.clone(), Arc::clone(&bus));
            let Some(bdf) = slot.bdf else {
                return Err(format!(
                    "slot '{}' declares domain '{}' but no fixed BDF",
                    slot.id, domain_name
                ));
            };
            pci.declare_slot(
                (bdf.bus, bdf.device, bdf.function),
                slot.window.map(|window| (window.base, window.size)),
                slot.guest_requests,
            )
            .map_err(|error| format!("slot '{}': {error}", slot.id))?;
            if mapped_domains.insert(domain_path.clone()) {
                // A boot-injected `pci0` host already owns a static window
                // covering the ECAM base in the root domain; mapping again
                // would overlap. Only dynamic-map the windows when they are
                // not already covered.
                let ecam_covered = bus
                    .dump_mappings(None)
                    .iter()
                    .any(|m| m.base <= SLOT_PCI_ECAM_BASE && m.base + m.size > SLOT_PCI_ECAM_BASE);
                if !ecam_covered {
                    bus.map_dynamic(
                        Arc::new(PciEcamTarget {
                            pci: Arc::clone(host),
                            base: SLOT_PCI_ECAM_BASE,
                            size: SLOT_PCI_ECAM_SIZE,
                        }),
                        SLOT_PCI_ECAM_BASE,
                        MemAttrs::rw(),
                        None,
                    )
                    .map_err(|error| {
                        format!(
                            "slot '{}' domain '{}': cannot map PCIe ECAM: {error}",
                            slot.id, domain_path
                        )
                    })?;
                    bus.map_dynamic(
                        Arc::new(PciMmioTarget {
                            pci: Arc::clone(host),
                            base: SLOT_PCI_MMIO_BASE,
                            size: SLOT_PCI_MMIO_SIZE,
                        }),
                        SLOT_PCI_MMIO_BASE,
                        MemAttrs::rw(),
                        None,
                    )
                    .map_err(|error| {
                        format!(
                            "slot '{}' domain '{}': cannot map PCIe MMIO: {error}",
                            slot.id, domain_path
                        )
                    })?;
                }
            }
        }
    }

    let template_configs = Arc::new(templates);
    let slot_buses = Arc::new(slot_buses);
    let catalog = Arc::clone(catalog);
    let manifest_dir = manifest_dir.to_path_buf();
    let world_map = platform.world_map.clone();
    let factory: SlotChildFactory = Box::new(move |slot, template_ref| {
        let template = template_configs
            .get(&template_ref.id)
            .ok_or_else(|| format!("unknown slot template '{}'", template_ref.id))?;
        let class = catalog
            .get(&template.kind)
            .ok_or_else(|| format!("unknown component kind '{}'", template.kind))?;
        class
            .validate_config_value(&template.config)
            .map_err(|error| format!("invalid config: {error}"))?;
        let level = template
            .fidelity
            .map(|fidelity| fidelity.level())
            .filter(|level| class.fidelities.contains(level))
            .unwrap_or_else(|| class.default_fidelity());
        let ComponentFactory::Unit(factory) = class.factory_for(level) else {
            return Err(format!(
                "slot template '{}' kind '{}' is not a unit component",
                template.id, template.kind
            ));
        };
        let id = UnitId::new(slot.id.clone());
        let domain = DomainPath::new(slot.domain.clone().unwrap_or_else(|| "root".to_string()));
        let ctx = ComponentBuildCtx {
            id: &id,
            domain: &domain,
            kind: &template.kind,
            config: &template.config,
            backend: template.backend,
            timing: template.timing,
            fidelity: level,
            manifest_dir: &manifest_dir,
            boot: None,
            mem_bus: slot_buses.get(&slot.id).cloned(),
            world: world_map.get(&domain).copied().unwrap_or_default(),
            function_reset: None,
            clock: Some(Clock::manual()),
            timeline: None,
            trace_sink: None,
            services: Default::default(),
        };
        factory(&ctx).map_err(|error| error.to_string())
    });
    let mut controller =
        HotplugController::new(expanded.slots.clone(), template_specs, factory, 4)?;
    let mut irq_router = IrqRouter::new();
    let registry = UnitRegistry::new();
    let mut host_guard = host.as_ref().map(|host| host.lock_or_recover());
    let mut env = SlotRealizeEnv {
        irq_router: &mut irq_router,
        registry: &registry,
        host: host_guard
            .as_deref_mut()
            .map(|guard| guard as &mut dyn std::any::Any),
        world_map: platform
            .world_map
            .iter()
            .map(|(path, world)| (path.as_str().to_string(), *world))
            .collect(),
    };
    controller.initialize(&mut env)?;
    drop(host_guard);
    Ok((Some(controller), host))
}

/// Options for the scheduler/run loop.
#[derive(Clone)]
pub struct RunOptions {
    /// Simulated time to run, in ns.
    pub run_time_ns: u64,
    /// Scheduler quantum, in ns.
    pub quantum_ns: u64,
    /// Instruction/step budget for firmware and free-running runs;
    /// `None` means the mode default applies.
    pub steps: Option<u64>,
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

/// Scheduler-backed [`SessionRuntime`].
///
/// The entry crate builds a [`BuiltPlatform`], wraps it here and attaches it to
/// the [`crate::Session`]. The session then drives the simulator step by step
/// instead of one blocking run.
pub struct SchedulerRuntime {
    built: BuiltPlatform,
    scheduler: Scheduler,
    scope_ids: Vec<ScopeId>,
    started: bool,
    hooks: Option<Box<dyn PlatformHooks>>,
}

/// Register the platform's authoritative execution scope handles on a
/// scheduler. Scope lifecycle state then has one owner: the ExecutionScope.
fn attach_platform_scopes(scheduler: &mut Scheduler, platform: &Platform) {
    let scopes: Vec<_> = platform.scopes().to_vec();
    for scope in scopes {
        scheduler.add_execution_scope(scope);
    }
}

impl SchedulerRuntime {
    /// Set up the scheduler for `built`, starting from `sim_now`.
    pub fn new(mut built: BuiltPlatform, options: &RunOptions, sim_now: u64) -> Self {
        let mut scheduler = Scheduler::new(options.quantum_ns);
        if let Some(timeline) = &options.timeline {
            scheduler.attach_timeline(Arc::clone(timeline));
        }
        attach_platform_scopes(&mut scheduler, &built.platform);
        for scope in &mut built.scopes {
            if scheduler.scope_state(scope.id).is_none() {
                scheduler.add_scope(scope.id);
            }
            for unit in &scope.units {
                scheduler.add_unit_in_scope(scope.id, Arc::clone(unit));
            }
            for bus in std::mem::take(&mut scope.sync_buses) {
                scheduler.attach_sync_bus_in_scope(scope.id, bus);
            }
        }
        for (scope, spec) in std::mem::take(&mut built.free_running) {
            if scheduler.scope_state(scope).is_none() {
                scheduler.add_scope(scope);
            }
            scheduler.attach_free_running(scope, spec);
        }
        for (scope, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
            scheduler.attach_lifecycle(scope, lifecycle);
        }
        let hooks = built.hooks.take();
        scheduler.set_now_ns(sim_now);
        let scope_ids = built.scopes.iter().map(|scope| scope.id).collect();
        Self {
            built,
            scheduler,
            scope_ids,
            started: false,
            hooks,
        }
    }

    /// The realized platform.
    pub fn built(&self) -> &BuiltPlatform {
        &self.built
    }

    /// Mutable access to the realized platform.
    pub fn built_mut(&mut self) -> &mut BuiltPlatform {
        &mut self.built
    }

    /// The scheduler driving the platform.
    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// Consume the runtime, returning the realized platform.
    pub fn into_built(self) -> BuiltPlatform {
        self.built
    }
}

impl SessionRuntime for SchedulerRuntime {
    fn start(&mut self) -> Result<(), String> {
        if !self.started {
            if let Some(hooks) = self.hooks.as_mut() {
                let mut ctx = RuntimeContext {
                    built: &mut self.built,
                    scheduler: &mut self.scheduler,
                };
                hooks.start(&mut ctx)?;
            } else {
                let scope_ids = self.scope_ids.clone();
                for id in scope_ids {
                    match self.scheduler.scope_state(id) {
                        Some(ExecutionScopeState::Created) => {
                            self.scheduler
                                .start_scope(id)
                                .map_err(|error| format!("start scope {id}: {error}"))?;
                        }
                        Some(ExecutionScopeState::Paused) => {
                            self.scheduler
                                .resume_scope(id)
                                .map_err(|error| format!("resume scope {id}: {error}"))?;
                        }
                        Some(ExecutionScopeState::Stopped) => {
                            self.scheduler
                                .restart_scope(id)
                                .map_err(|error| format!("start scope {id}: {error}"))?;
                        }
                        _ => {}
                    }
                }
            }
            self.started = true;
        } else {
            let scope_ids = self.scope_ids.clone();
            for id in scope_ids {
                match self.scheduler.scope_state(id) {
                    Some(ExecutionScopeState::Paused) => {
                        self.scheduler
                            .resume_scope(id)
                            .map_err(|error| format!("resume scope {id}: {error}"))?;
                    }
                    Some(ExecutionScopeState::Created) => {
                        self.scheduler
                            .start_scope(id)
                            .map_err(|error| format!("start scope {id}: {error}"))?;
                    }
                    Some(ExecutionScopeState::Stopped) => {
                        self.scheduler
                            .restart_scope(id)
                            .map_err(|error| format!("resume scope {id}: {error}"))?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.started {
            let scope_ids = self.scope_ids.clone();
            for id in scope_ids {
                if self.scheduler.scope_state(id) == Some(ExecutionScopeState::Running) {
                    self.scheduler
                        .pause_scope(id)
                        .map_err(|error| format!("pause scope {id}: {error}"))?;
                }
            }
        }
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, String> {
        let before = self.scheduler.now_ns();
        if self.scheduler.has_free_running() {
            if self.scheduler.has_active_free_running() {
                self.scheduler
                    .run_quantum(budget_ns.max(1))
                    .map_err(|error| error.to_string())?;
            }
        } else {
            self.scheduler
                .run_default(budget_ns)
                .map_err(|error| error.to_string())?;
        }
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut self.built,
                scheduler: &mut self.scheduler,
            };
            hooks.after_quantum(&mut ctx)?;
        }
        drain_platform_qos(&self.built.platform, self.scheduler.timeline());
        Ok(self.scheduler.now_ns().saturating_sub(before))
    }

    fn now_ns(&self) -> u64 {
        self.scheduler.now_ns()
    }

    fn reset_requested(&mut self) -> bool {
        if let Some(hooks) = self.hooks.as_mut() {
            if hooks.reset_requested(&self.built) {
                return true;
            }
        }
        matches!(
            self.built.take_exit_request(),
            Some(ExitRequest {
                kind: ExitKind::Reset,
                ..
            })
        )
    }

    fn metrics_snapshot(&self) -> Option<MetricsBundle> {
        Some(collect_metrics(
            &self.built.platform,
            &self.built.unit_models,
        ))
    }

    fn checker_snapshot(&self) -> Option<CheckerBundle> {
        let violations = self
            .built
            .checker
            .as_ref()
            .map(|checker| checker.violations())
            .unwrap_or_default();
        Some(CheckerBundle::from_violations(
            self.built.checker_mode,
            violations,
        ))
    }

    fn hotplug_submit(&mut self, request: SlotRequest) -> Result<SlotSubmit, String> {
        let controller = self
            .built
            .hotplug
            .as_mut()
            .ok_or_else(|| "no hotplug slots are declared by this manifest".to_string())?;
        Ok(controller.submit(request))
    }

    fn hotplug_step(&mut self) -> Vec<SlotCompletion> {
        self.built.hotplug_step()
    }

    fn hotplug_snapshot(&self) -> Option<HotplugSnapshot> {
        self.built.hotplug.as_ref().map(HotplugController::snapshot)
    }

    fn summary(&self) -> Option<RuntimeSummary> {
        let domains = self
            .built
            .platform
            .domains
            .iter()
            .map(|domain| DomainSummary {
                path: domain.path.as_str().to_string(),
                units: domain.units.inner().all_units().len(),
            })
            .collect();
        let units = self
            .built
            .platform
            .domains
            .iter()
            .map(|domain| domain.units.inner().all_units().len())
            .sum();
        let scopes = self
            .built
            .scopes
            .iter()
            .map(|scope| ScopeSummary {
                id: scope.id,
                mode: scope.mode.name().to_string(),
                units: scope.units.len(),
                exec_units: scope.exec_units,
            })
            .collect();
        Some(RuntimeSummary {
            domains,
            units,
            executable_units: self.built.exec_units.len(),
            scopes,
            boundaries: self.built.platform.boundaries().len(),
        })
    }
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
    /// Boot input/arguments were invalid.
    InvalidInput(String),
    /// The firmware boot path failed.
    Boot(String),
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecuteError::Build(error) => write!(formatter, "platform build failed: {error}"),
            ExecuteError::StartScope(error) => write!(formatter, "scope start failed: {error}"),
            ExecuteError::Run(error) => write!(formatter, "simulation failed: {error}"),
            ExecuteError::InvalidInput(error) => write!(formatter, "invalid input: {error}"),
            ExecuteError::Boot(error) => write!(formatter, "boot failed: {error}"),
        }
    }
}

impl std::error::Error for ExecuteError {}

fn drain_platform_qos(platform: &Platform, timeline: Option<&TimelineHandle>) {
    let adapters: Vec<Arc<rhetsim_core::qos::TimedQosAdapter>> = platform
        .boundaries()
        .iter()
        .filter_map(|boundary| boundary.timed_qos())
        .collect();
    crate::qos_poll::drain_qos_completions(&adapters, timeline);
}

/// Realize and run a document, including scheduler setup and guest reboots.
///
/// `build` is called on every reboot and must return a fresh platform; the
/// entry layer provides the build closure (composition, adapters and
/// catalog). `on_checker` runs after every completed scheduler iteration so
/// the entry can report checker state.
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
        let mut built =
            build(options.checker_mode, options.timeline.clone()).map_err(ExecuteError::Build)?;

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

        if built.exec_units.is_empty() && built.free_running.is_empty() {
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
        attach_platform_scopes(&mut scheduler, &built.platform);
        for scope in &mut built.scopes {
            if scheduler.scope_state(scope.id).is_none() {
                scheduler.add_scope(scope.id);
            }
            for unit in &scope.units {
                scheduler.add_unit_in_scope(scope.id, Arc::clone(unit));
            }
            for bus in std::mem::take(&mut scope.sync_buses) {
                scheduler.attach_sync_bus_in_scope(scope.id, bus);
            }
        }
        for (scope, spec) in std::mem::take(&mut built.free_running) {
            if scheduler.scope_state(scope).is_none() {
                scheduler.add_scope(scope);
            }
            scheduler.attach_free_running(scope, spec);
        }
        for (scope, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
            scheduler.attach_lifecycle(scope, lifecycle);
        }
        scheduler.set_now_ns(sim_now);
        let mut hooks = built.hooks.take();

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
        if let Some(hooks) = hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut built,
                scheduler: &mut scheduler,
            };
            hooks.start(&mut ctx).map_err(ExecuteError::StartScope)?;
        } else {
            for id in &scope_ids {
                match scheduler.scope_state(*id) {
                    Some(ExecutionScopeState::Created) => {
                        scheduler
                            .start_scope(*id)
                            .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
                    }
                    Some(ExecutionScopeState::Paused) => {
                        scheduler
                            .resume_scope(*id)
                            .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
                    }
                    Some(ExecutionScopeState::Stopped) => {
                        scheduler
                            .restart_scope(*id)
                            .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
                    }
                    _ => {}
                }
            }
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

        if scheduler.has_free_running() {
            let mut slices = 0u64;
            let started_ns = scheduler.now_ns();
            let has_deterministic_units = built
                .scopes
                .iter()
                .any(|scope| scope.exec_units > 0 && !scheduler.is_free_running(scope.id));
            loop {
                if !scheduler.has_active_free_running() {
                    break;
                }
                if has_deterministic_units
                    && options.run_time_ns > 0
                    && scheduler.now_ns().saturating_sub(started_ns) >= options.run_time_ns
                {
                    break;
                }
                if let Err(error) = scheduler.run_quantum(options.quantum_ns.max(1)) {
                    on_checker(built.checker.as_ref());
                    return Err(ExecuteError::Run(error.to_string()));
                }
                slices += 1;
                if let Some(hooks) = hooks.as_mut() {
                    let mut ctx = RuntimeContext {
                        built: &mut built,
                        scheduler: &mut scheduler,
                    };
                    if let Err(error) = hooks.after_quantum(&mut ctx) {
                        on_checker(built.checker.as_ref());
                        return Err(ExecuteError::Run(error));
                    }
                }
            }
            info!(target: "sched", "Simulation complete:");
            info!(target: "sched", "  Slices executed: {slices}");
            info!(target: "sched", "  Total ns elapsed: {}", scheduler.now_ns().saturating_sub(sim_now));
        } else {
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
                        {
                            let mut timeline = timeline.lock_or_recover();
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
        }
        drain_platform_qos(&built.platform, options.timeline.as_ref());
        if let Some(hooks) = hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut built,
                scheduler: &mut scheduler,
            };
            if let Err(error) = hooks.finish(&mut ctx) {
                on_checker(built.checker.as_ref());
                return Err(ExecuteError::Run(error));
            }
        }
        on_checker(built.checker.as_ref());

        for id in &scope_ids {
            let _ = scheduler.stop_scope_preserving_state(*id);
        }
        let exit_request = built.take_exit_request();
        if let Some(ExitRequest {
            kind: ExitKind::Failure,
            code,
        }) = exit_request
        {
            return Err(ExecuteError::Run(match code {
                Some(code) => format!("guest reported failure (code {code})"),
                None => "guest reported failure".to_string(),
            }));
        }
        let reset = hooks
            .as_mut()
            .is_some_and(|hooks| hooks.reset_requested(&built))
            || matches!(
                exit_request,
                Some(ExitRequest {
                    kind: ExitKind::Reset,
                    ..
                })
            );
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
            {
                let mut timeline = timeline.lock_or_recover();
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
