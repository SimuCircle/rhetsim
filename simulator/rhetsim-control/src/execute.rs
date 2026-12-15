//! Generic manifest realization and execution.
//!
//! This module owns the realizer call, checker wiring, executable-unit scan,
//! scope grouping, the scheduler run loop, the document route dispatcher
//! shared by quick and manifest sources, and the scheduler-backed
//! [`SessionRuntime`] used by incremental session execution.

use crate::checker::CheckerBundle;
use crate::metrics::{collect_metrics, collect_unit_models, MetricsBundle, UnitModelInfo};
use crate::session::{DomainSummary, RuntimeSummary, ScopeSummary, SessionRuntime};
use rhetsim_bus_pci::{PciEcamTarget, PciHost, PciMmioTarget};
use rhetsim_component::{
    Clock, ComponentBuildCtx, ComponentCatalog, ComponentFactory, DomainPath, ExecutionScopeKind,
    ScopeId,
};
use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::mem::MemAttrs;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::time::{ClockDomain, HostTimeBridge, TimelineHandle};
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_hotplug::{
    HotplugController, HotplugSnapshot, SlotChildFactory, SlotCompletion, SlotRealizeEnv,
    SlotRequest, SlotSubmit, SlotTemplateSpec,
};
use rhetsim_manifest::{
    ComponentRegistry, FidelityRequest, ManifestDocument, Platform, Realizer, SlotTemplateDesc,
};
use rhetsim_runtime::Scheduler;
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
}

/// Forwards component MMIO/IRQ trace events into the canonical timeline.
struct TimelineTraceSink {
    timeline: TimelineHandle,
}

impl rhetsim_component::TraceSink for TimelineTraceSink {
    fn emit(&self, event: rhetsim_component::TraceEvent) {
        let kind = match event.category.as_str() {
            "mmio" => "mmio.event",
            "irq" | "plic" | "clint" => "irq.event",
            _ => return,
        };
        if let Ok(mut timeline) = self.timeline.lock() {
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
    let catalog = Arc::new(catalog);
    let mut realizer = Realizer::with_catalog_and_registry(Arc::clone(&catalog), registry)
        .with_clock(Clock::manual());
    if let Some(timeline) = timeline {
        realizer = realizer
            .with_timeline(timeline.clone())
            .with_trace_sink(Arc::new(TimelineTraceSink { timeline }));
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
    let host = if bound {
        Some(Arc::new(Mutex::new(PciHost::with_ecam_base(
            SLOT_PCI_ECAM_BASE,
        ))))
    } else {
        None
    };
    let mut slot_buses: BTreeMap<String, Arc<MemBus>> = BTreeMap::new();
    let mut mapped_domains: BTreeSet<String> = BTreeSet::new();
    if let Some(host) = &host {
        let mut pci = host
            .lock()
            .map_err(|_| "hotplug PCI host lock poisoned".to_string())?;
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

    let template_configs = Arc::new(templates);
    let slot_buses = Arc::new(slot_buses);
    let catalog = Arc::clone(catalog);
    let manifest_dir = manifest_dir.to_path_buf();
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
            function_reset: None,
            clock: Some(Clock::manual()),
            timeline: None,
            trace_sink: None,
        };
        factory(&ctx).map_err(|error| error.to_string())
    });
    let mut controller =
        HotplugController::new(expanded.slots.clone(), template_specs, factory, 4)?;
    let mut irq_router = IrqRouter::new();
    let registry = UnitRegistry::new();
    let mut host_guard = match &host {
        Some(host) => Some(
            host.lock()
                .map_err(|_| "hotplug PCI host lock poisoned".to_string())?,
        ),
        None => None,
    };
    let mut env = SlotRealizeEnv {
        irq_router: &mut irq_router,
        registry: &registry,
        host: host_guard
            .as_deref_mut()
            .map(|guard| guard as &mut dyn std::any::Any),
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
    paused: bool,
}

impl SchedulerRuntime {
    /// Set up the scheduler for `built`, starting from `sim_now`.
    pub fn new(mut built: BuiltPlatform, options: &RunOptions, sim_now: u64) -> Self {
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
        let scope_ids = built.scopes.iter().map(|scope| scope.id).collect();
        Self {
            built,
            scheduler,
            scope_ids,
            started: false,
            paused: false,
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
            for id in &self.scope_ids {
                self.built
                    .platform
                    .start_scope(*id)
                    .map_err(|error| format!("start scope {id}: {error}"))?;
                self.scheduler
                    .start_scope(*id)
                    .map_err(|error| format!("start scope {id}: {error}"))?;
            }
            self.started = true;
        } else if self.paused {
            for id in &self.scope_ids {
                self.built
                    .platform
                    .resume_scope(*id)
                    .map_err(|error| format!("resume scope {id}: {error}"))?;
                self.scheduler
                    .resume_scope(*id)
                    .map_err(|error| format!("resume scope {id}: {error}"))?;
            }
            self.paused = false;
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.started && !self.paused {
            for id in &self.scope_ids {
                self.built
                    .platform
                    .pause_scope(*id)
                    .map_err(|error| format!("pause scope {id}: {error}"))?;
                self.scheduler
                    .pause_scope(*id)
                    .map_err(|error| format!("pause scope {id}: {error}"))?;
            }
            self.paused = true;
        }
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, String> {
        let before = self.scheduler.now_ns();
        self.scheduler
            .run_default(budget_ns)
            .map_err(|error| error.to_string())?;
        Ok(self.scheduler.now_ns().saturating_sub(before))
    }

    fn now_ns(&self) -> u64 {
        self.scheduler.now_ns()
    }

    fn reset_requested(&self) -> bool {
        self.built.exec_units.iter().any(|(_, _, unit)| {
            unit.lock()
                .map(|unit| unit.reset_requested())
                .unwrap_or(false)
        })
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
        let BuiltPlatform {
            hotplug,
            hotplug_host,
            ..
        } = &mut self.built;
        let Some(controller) = hotplug.as_mut() else {
            return Vec::new();
        };
        let mut host_guard = hotplug_host.as_ref().map(|host| match host.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        });
        let mut irq_router = IrqRouter::new();
        let registry = UnitRegistry::new();
        let completions = {
            let mut env = SlotRealizeEnv {
                irq_router: &mut irq_router,
                registry: &registry,
                host: host_guard
                    .as_deref_mut()
                    .map(|guard| guard as &mut dyn std::any::Any),
            };
            controller.step(&mut env)
        };
        // Mediated guest Slot Control writes become ordinary queued slot
        // actions; they are accepted or denied by the controller policy.
        if let Some(host) = host_guard.as_deref_mut() {
            for request in host.take_guest_slot_requests() {
                let Some(slot) = controller.slot_for_bdf(request.bdf).map(str::to_string) else {
                    continue;
                };
                let action = match request.action {
                    rhetsim_bus_pci::GuestSlotAction::PowerOn => {
                        rhetsim_hotplug::SlotAction::PowerOn
                    }
                    rhetsim_bus_pci::GuestSlotAction::PowerOff => {
                        rhetsim_hotplug::SlotAction::PowerOff
                    }
                    rhetsim_bus_pci::GuestSlotAction::Attention { asserted } => {
                        rhetsim_hotplug::SlotAction::Attention { asserted }
                    }
                };
                let _ = controller.submit_guest(&slot, action);
            }
        }
        completions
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

/// Top-level execution route for a manifest source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentRoute {
    /// Realize the manifest into a platform and drive it with the scheduler.
    Platform,
    /// Boot firmware/kernel assets through the frontend's firmware runner.
    FirmwareBoot,
}

/// Decide how a manifest document runs from its declarations, not from its
/// source or machine name.
pub fn document_route(document: &ManifestDocument, firmware_override: bool) -> DocumentRoute {
    let boot = document.boot();
    if let Some(route) = boot.and_then(|boot| boot.route) {
        return match route {
            rhetsim_manifest::manifest::BootRoute::Firmware => DocumentRoute::FirmwareBoot,
            rhetsim_manifest::manifest::BootRoute::Platform => DocumentRoute::Platform,
        };
    }
    let has_firmware = firmware_override || boot.is_some_and(|boot| boot.firmware.is_some());
    if has_firmware {
        DocumentRoute::FirmwareBoot
    } else {
        DocumentRoute::Platform
    }
}

/// Result of executing a document through its selected route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentReport {
    /// Whether executable work ran.
    pub executed: bool,
}

/// Single entry point for running a manifest document.
///
/// Platform documents use the realized platform and scheduler loop;
/// firmware-boot documents delegate to the frontend-supplied boot runner.
#[allow(clippy::too_many_arguments)]
pub fn execute_document<F, B>(
    route: DocumentRoute,
    document: &ManifestDocument,
    manifest_dir: &Path,
    options: &RunOptions,
    build: F,
    mut boot: B,
    on_checker: &mut dyn FnMut(Option<&Arc<MemChecker>>),
) -> Result<DocumentReport, ExecuteError>
where
    F: FnMut(CheckerMode, Option<TimelineHandle>) -> Result<BuiltPlatform, String>,
    B: FnMut(&ManifestDocument, &Path, &RunOptions) -> Result<bool, ExecuteError>,
{
    match route {
        DocumentRoute::Platform => {
            execute(options, build, on_checker).map(|report| DocumentReport {
                executed: report.executed,
            })
        }
        DocumentRoute::FirmwareBoot => {
            boot(document, manifest_dir, options).map(|executed| DocumentReport { executed })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers;
    use crate::request::{MachineRef, Overrides, X86Overrides};
    use rhetsim_manifest::manifest::{BootDesc, Manifest};

    fn document_with_firmware(firmware: Option<&str>) -> ManifestDocument {
        ManifestDocument::Author(Manifest {
            name: "route-test".to_string(),
            templates: Vec::new(),
            slots: Vec::new(),
            units: Vec::new(),
            buses: Vec::new(),
            boot: BootDesc {
                firmware: firmware.map(str::to_string),
                ..BootDesc::default()
            },
            profile: None,
        })
    }

    fn options() -> RunOptions {
        RunOptions {
            run_time_ns: 0,
            quantum_ns: 1,
            max_reboots: 0,
            checker_mode: CheckerMode::Off,
            timeline: None,
        }
    }

    #[test]
    fn quick_machine_route_follows_manifest_config() {
        let registry = providers::default_registry();
        let riscv_default = registry
            .resolve(&MachineRef::new("virt"))
            .unwrap()
            .build(&Overrides::default())
            .unwrap();
        assert_eq!(
            document_route(&ManifestDocument::Author(riscv_default), false),
            DocumentRoute::FirmwareBoot
        );
        let riscv = registry
            .resolve(&MachineRef::new("virt"))
            .unwrap()
            .build(&Overrides {
                firmware: Some("/tmp/fw.bin".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(
            document_route(&ManifestDocument::Author(riscv), false),
            DocumentRoute::FirmwareBoot
        );

        let x86 = registry
            .resolve(&MachineRef::new("x86-kvm"))
            .unwrap()
            .build(&Overrides {
                x86: Some(X86Overrides {
                    payload: Some("/tmp/x86-payload.bin".into()),
                    ..X86Overrides::default()
                }),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(
            document_route(&ManifestDocument::Author(x86), false),
            DocumentRoute::Platform
        );
    }

    #[test]
    fn file_route_follows_firmware_declaration() {
        assert_eq!(
            document_route(&document_with_firmware(None), false),
            DocumentRoute::Platform
        );
        assert_eq!(
            document_route(&document_with_firmware(None), true),
            DocumentRoute::FirmwareBoot
        );
        assert_eq!(
            document_route(&document_with_firmware(Some("fw.bin")), false),
            DocumentRoute::FirmwareBoot
        );
    }

    #[test]
    fn explicit_route_overrides_firmware_inference() {
        let route_doc = |route, firmware: Option<&str>| {
            ManifestDocument::Author(Manifest {
                name: "route-test".to_string(),
                templates: Vec::new(),
                slots: Vec::new(),
                units: Vec::new(),
                buses: Vec::new(),
                boot: BootDesc {
                    route: Some(route),
                    firmware: firmware.map(str::to_string),
                    ..BootDesc::default()
                },
                profile: None,
            })
        };
        let platform = route_doc(
            rhetsim_manifest::manifest::BootRoute::Platform,
            Some("OVMF.fd"),
        );
        assert_eq!(document_route(&platform, false), DocumentRoute::Platform);
        assert_eq!(document_route(&platform, true), DocumentRoute::Platform);

        let firmware = route_doc(rhetsim_manifest::manifest::BootRoute::Firmware, None);
        assert_eq!(
            document_route(&firmware, false),
            DocumentRoute::FirmwareBoot
        );
    }

    #[test]
    fn execute_document_dispatches_each_route() {
        let mut on_checker = |_checker: Option<&Arc<MemChecker>>| {};
        let booted = std::cell::Cell::new(false);
        let report = execute_document(
            DocumentRoute::FirmwareBoot,
            &document_with_firmware(Some("fw.bin")),
            Path::new("."),
            &options(),
            |_, _| Err("platform route must not run".to_string()),
            |_, _, _| {
                booted.set(true);
                Ok(true)
            },
            &mut on_checker,
        )
        .unwrap();
        assert!(booted.get());
        assert!(report.executed);

        let result = execute_document(
            DocumentRoute::Platform,
            &document_with_firmware(None),
            Path::new("."),
            &options(),
            |_, _| Err("intentional build failure".to_string()),
            |_, _, _| panic!("firmware route must not run"),
            &mut on_checker,
        );
        assert!(matches!(result, Err(ExecuteError::Build(_))));
    }
}
