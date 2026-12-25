//! Generic manifest realization and execution.
//!
//! This module owns the realizer call, checker wiring, executable-unit scan,
//! scope grouping, the scheduler run loop, the document route dispatcher
//! shared by quick and manifest sources, and the scheduler-backed
//! [`crate::session::SessionRuntime`] used by incremental session execution.

use crate::metrics::UnitModelInfo;
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::error::OrchestrationResult;
use rhetsim_core::host::{ExitRequest, ShutdownSink};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::Unit;
use rhetsim_hotplug::{
    HotplugController, SlotCompletion, SlotOutcome, SlotRealizeEnv, SlotSnapshot,
};
use rhetsim_kit::{BoundaryKind, DomainPath, ExecutionScopeKind, ScopeId, SharedCatalog};
use rhetsim_pci::PciHost;
use rhetsim_realizer::Platform;
use rhetsim_runtime::{FreeRunningLifecycle, FreeRunningScope, Scheduler};
use scheduler::SchedulerCore;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

mod build;
mod hotplug;
mod hotplug_domain;
mod run;
mod runtime;
mod scheduler;

pub use build::build_platform;
pub use run::execute;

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
    boundary_kinds: impl Iterator<Item = BoundaryKind>,
) -> bool {
    let all_deterministic = scope_modes
        .into_iter()
        .all(|mode| mode == ExecutionScopeKind::Deterministic);
    let has_external_boundary = boundary_kinds
        .into_iter()
        .any(|kind| kind == BoundaryKind::ExternalDomain);
    all_deterministic
        && !has_free_running
        && !has_kvm_backend
        && !has_non_deterministic_model
        && !has_external_boundary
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

    /// Sample per-component metrics for this realized platform.
    pub fn metrics_bundle(&self) -> crate::metrics::MetricsBundle {
        crate::metrics::collect_metrics(&self.platform, &self.unit_models)
    }

    /// Snapshot the checker gate for this realized platform.
    pub fn checker_bundle(&self) -> crate::checker::CheckerBundle {
        let violations = self
            .checker
            .as_ref()
            .map(|checker| checker.violations())
            .unwrap_or_default();
        crate::checker::CheckerBundle::from_violations(self.checker_mode, violations)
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
    /// selected the KVM backend, no declared model reports itself as
    /// non-deterministic, and no boundary connects to an external process
    /// adapter.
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
            self.has_free_running || !self.free_running.is_empty(),
            kvm_backend,
            non_deterministic_model,
            self.platform
                .boundaries()
                .iter()
                .map(|boundary| boundary.kind()),
        )
    }

    /// Count live unit kinds in the realized platform and container-owned
    /// hotplug children.
    pub fn live_unit_kinds(&self) -> BTreeMap<String, usize> {
        let mut kinds = BTreeMap::new();
        for unit in self.platform.all_units() {
            let guard = unit.lock_or_recover();
            *kinds.entry(guard.kind().to_string()).or_insert(0) += 1;
        }
        if let Some(hotplug) = &self.hotplug {
            for (kind, count) in hotplug.live_unit_kinds() {
                *kinds.entry(kind).or_insert(0) += count;
            }
        }
        kinds
    }

    /// Snapshot the initial/current slot state and completion history.
    pub fn slot_evidence(
        &self,
    ) -> Option<(Vec<SlotSnapshot>, Vec<SlotSnapshot>, Vec<SlotCompletion>)> {
        let controller = self.hotplug.as_ref()?;
        let current = controller.snapshot().slots;
        let initial = self
            .hotplug_initial
            .clone()
            .unwrap_or_else(|| current.clone());
        Some((initial, current, self.hotplug_history.clone()))
    }

    /// Mediate guest slot-control requests and advance the hotplug
    /// controller by one deterministic step.
    pub fn hotplug_step(&mut self) -> Vec<SlotCompletion> {
        let BuiltPlatform {
            hotplug,
            hotplug_host,
            platform,
            hotplug_history,
            ..
        } = self;
        let Some(controller) = hotplug.as_mut() else {
            return Vec::new();
        };
        let world_map = hotplug::slot_world_map(platform);
        let slot_buses = hotplug::slot_bus_map(platform);
        let mut host_guard = hotplug_host.as_ref().map(|host| host.lock_or_recover());
        let mut completions = Vec::new();
        // Drain guest Slot Control writes before advancing the controller so
        // accepted requests are processed at this step boundary. Denied
        // requests produce explicit error completions instead of vanishing.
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
                if !request.allowed {
                    if let Some(completion) = controller.reject_guest_request(
                        &slot,
                        action,
                        "guest requests are disabled for this slot",
                    ) {
                        completions.push(completion);
                    }
                    continue;
                }
                let submit = controller.submit_guest(&slot, action);
                if let Some(completion) = controller.guest_denial_completion(&submit) {
                    completions.push(completion);
                }
            }
        }
        let stepped = {
            let rhetsim_realizer::DomainRuntime {
                units, irq_router, ..
            } = platform.root_mut();
            let mut env = SlotRealizeEnv {
                irq_router,
                registry: units.inner(),
                host: host_guard
                    .as_deref_mut()
                    .map(|guard| guard as &mut dyn rhetsim_core::pci::PciSlotHost),
                slot_buses,
                world_map,
            };
            controller.step(&mut env)
        };
        completions.extend(stepped);
        for completion in &completions {
            log_slot_completion(completion);
        }
        hotplug_history.extend(completions.iter().cloned());
        completions
    }
}

pub(crate) fn slot_completion_detail(completion: &SlotCompletion) -> String {
    let request_id = completion
        .request_id
        .map_or_else(|| "none".to_string(), |id| id.to_string());
    format!(
        "request_id={request_id} slot={} action={} forced={} presence={} power={} attention={} state={} detail={}",
        completion.slot,
        completion.action,
        completion.forced,
        completion.state.presence.name(),
        completion.state.power.name(),
        completion.state.attention.name(),
        completion.state.state.name(),
        completion.detail
    )
}

fn log_slot_completion(completion: &SlotCompletion) {
    let state = &completion.state;
    tracing::info!(
        target: "boot",
        "slot.event kind={} slot={} action={} outcome={} forced={} presence={} power={} attention={} state={} detail={}",
        completion.event_kind(),
        completion.slot,
        completion.action,
        match completion.outcome {
            SlotOutcome::Completed => "completed",
            SlotOutcome::Error => "error",
        },
        completion.forced,
        state.presence.name(),
        state.power.name(),
        state.attention.name(),
        state.state.name(),
        completion.detail
    );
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
    fn start(&mut self, _ctx: &mut RuntimeContext<'_>) -> OrchestrationResult<()> {
        Ok(())
    }

    /// Service platform work at a scheduler step boundary.
    fn after_quantum(&mut self, _ctx: &mut RuntimeContext<'_>) -> OrchestrationResult<()> {
        Ok(())
    }

    /// Finalize the run (summaries, reports, dumps) after the last quantum.
    fn finish(&mut self, _ctx: &mut RuntimeContext<'_>) -> OrchestrationResult<()> {
        Ok(())
    }

    /// Whether the platform requested a guest reboot.
    fn reset_requested(&mut self, _built: &BuiltPlatform) -> bool {
        false
    }

    /// Take the pending guest exit request captured by the hooks, if any.
    ///
    /// This is a one-shot consumption point; callers that need the request
    /// for later decisions must keep their own copy.
    fn take_exit_request(&mut self) -> Option<ExitRequest> {
        None
    }

    /// Ask the guest platform to power down gracefully.
    ///
    /// Returns `Ok(true)` when a guest-facing powerdown request was delivered
    /// and the caller should wait for the guest to exit, or `Ok(false)` when
    /// the platform has no host-initiated powerdown path and must be force
    /// stopped after the shutdown timeout.
    fn request_guest_poweroff(
        &mut self,
        _ctx: &mut RuntimeContext<'_>,
    ) -> OrchestrationResult<bool> {
        Ok(false)
    }
}

/// A realized platform plus the lookup/grouping data the scheduler needs.
pub struct BuiltPlatform {
    /// Authoritative shared simulation clock (also injected into component
    /// build contexts by the realizer).
    pub clock: rhetsim_kit::Clock,
    /// Realized platform graph.
    pub platform: Platform,
    /// Shared runtime component catalog (updated by session `ip load/unload`).
    pub catalog: SharedCatalog,
    /// Container-owned hotplug slots, when the manifest declares any.
    pub hotplug: Option<HotplugController>,
    /// Shared PCI host backing domain-bound slots, when declared.
    pub hotplug_host: Option<Arc<Mutex<PciHost>>>,
    /// Initial slot snapshot captured when the controller was built.
    pub hotplug_initial: Option<Vec<SlotSnapshot>>,
    /// Completions produced by `hotplug_step` for evidence.
    pub hotplug_history: Vec<SlotCompletion>,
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
    /// Whether this platform was built with free-running scopes (latched so
    /// replayability stays conservative after they are attached/consumed).
    pub has_free_running: bool,
    /// Free-running scope specs to attach to the scheduler, keyed by scope.
    pub free_running: Vec<(ScopeId, FreeRunningScope)>,
    /// Power lifecycle hooks for free-running scopes.
    pub free_running_lifecycles: BTreeMap<ScopeId, Arc<dyn FreeRunningLifecycle>>,
    /// Shutdown sinks per domain, snapshotted before units are consumed.
    pub exit_sinks: Vec<(DomainPath, Vec<Arc<dyn ShutdownSink>>)>,
    /// Optional platform run hooks (boot services).
    pub hooks: Option<Box<dyn PlatformHooks>>,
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
    /// Override the instruction budget of free-running scopes built for this
    /// run. `None` keeps each scope's built-in limit; `Some(u64::MAX)` makes
    /// the run budget (time or interactive lifetime) the only stop condition.
    pub free_running_max_steps: Option<u64>,
    /// Maximum guest reboot count.
    pub max_reboots: u64,
    /// Checker mode used by the platform builder.
    pub checker_mode: CheckerMode,
    /// Optional timeline sink.
    pub timeline: Option<TimelineHandle>,
}

/// Apply the per-run free-running instruction budget to realized scopes.
pub(crate) fn apply_free_running_budget(built: &mut BuiltPlatform, options: &RunOptions) {
    let Some(max_steps) = options.free_running_max_steps else {
        return;
    };
    for (_, spec) in &mut built.free_running {
        spec.max_steps = max_steps;
    }
}

/// Result of a completed run.
pub struct ExecuteReport {
    /// Last realized platform.
    pub built: BuiltPlatform,
    /// Guest reboots performed.
    pub reboots: u64,
    /// Final simulated time.
    pub simulated_ns: u64,
    /// Executed scheduler quanta or free-running slices.
    pub steps: u64,
    /// Whether the platform had executable units and ran.
    pub executed: bool,
}

/// Scheduler-backed [`crate::session::SessionRuntime`].
///
/// The entry crate builds a [`BuiltPlatform`], wraps it here and attaches it to
/// the [`crate::Session`]. The session then drives the simulator step by step
/// instead of one blocking run.
pub struct SchedulerRuntime {
    built: BuiltPlatform,
    core: SchedulerCore,
    started: bool,
    finished: bool,
    deferred_exit: Option<ExitRequest>,
}
/// Failure while realizing or running a platform.
#[derive(Debug)]
pub enum ExecuteError {
    /// Platform realization failed.
    Build(rhetsim_core::error::OrchestrationError),
    /// Starting an execution scope failed.
    StartScope(rhetsim_core::error::OrchestrationError),
    /// The scheduler run failed.
    Run(rhetsim_core::error::OrchestrationError),
    /// Boot input/arguments were invalid.
    InvalidInput(rhetsim_core::error::OrchestrationError),
    /// The firmware boot path failed.
    Boot(rhetsim_core::error::OrchestrationError),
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
