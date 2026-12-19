//! Scheduler — scope-gated round-robin execution driver for executable Units,
//! with an event-driven mode for timed participants.

use crate::mttcg::{run_mttcg_boot, MttcgConfig, MttcgMode, MttcgTuning};
use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{ClockDomain, TimelineHandle};
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_kit::{
    DomainPath, ExecutionScope, ExecutionScopeKind, ExecutionScopeState, ScopeOrigin,
};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// Instructions a free-running scope may execute per scheduler quantum.
/// Bounds each engine call so the scheduler can service platform hooks
/// (scripted input, power requests, boot sequence, console) between slices.
pub const FREE_RUNNING_SLICE_STEPS: u64 = 100_000;

type UnitArc = Arc<Mutex<Box<dyn Unit>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerState {
    Idle,
    Running,
    Paused,
    Terminated,
}

/// Scheduler-visible lifecycle state of an execution scope.
///
/// This is an alias of the platform [`ExecutionScopeState`] so the scheduler
/// never maintains a second copy of scope lifecycle state.
pub type ScopeRunState = ExecutionScopeState;

#[derive(Debug, Clone, Default)]
pub struct SchedulerStats {
    pub total_ns_elapsed: u64,
    pub quanta_executed: u64,
    pub units_count: usize,
}

struct ScopedUnit {
    scope: u32,
    unit: UnitArc,
}

struct ScopedSyncBus {
    scope: u32,
    bus: SyncBus,
}

type FreeRunningSliceResult = (
    u32,
    u64,
    std::thread::Result<Result<crate::mttcg::MttcgStats, String>>,
);

/// One free-running (MTTCG) scope: the harts, shared device hooks and run
/// knobs the runtime engine consumes. The composition root assembles these;
/// the scheduler runs each one through the MTTCG engine instead of stepping
/// its units per quantum.
pub struct FreeRunningScope {
    /// Guest harts in hart order.
    pub harts: Vec<Box<dyn MttcgHart>>,
    /// Timer/interrupt/console device set shared by the harts.
    pub platform: Arc<dyn MttcgPlatform>,
    /// MTTCG engine configuration.
    pub config: MttcgConfig,
    /// Effective MTTCG mode.
    pub mode: MttcgMode,
    /// Idle/init tuning constants.
    pub tuning: MttcgTuning,
    /// Stop flag shared with the guest finisher and the console.
    pub stop: Arc<std::sync::atomic::AtomicBool>,
    /// Instruction budget for the whole run (0 = unlimited).
    pub max_steps: u64,
    /// Platform-level fence epoch, kept alive across scheduler slices so a
    /// remote FENCE.I raised in one slice is still observed by every hart in
    /// the next.
    pub fence_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Interactive console mode.
    pub interactive: bool,
    /// Console output sink.
    pub console_out: Option<Box<dyn std::io::Write + Send>>,
    /// Accumulated console bytes for evidence/dumps.
    pub all_output: Vec<u8>,
    /// Host input poll hook (keyboard/stdin).
    pub poll_io: Option<Box<dyn Fn() + Send + Sync>>,
    /// Device poll hook (net/child slots).
    pub device_poll: Option<Box<dyn Fn() + Send + Sync>>,
    /// Next device event deadline in ticks, if any.
    pub device_next_event: Option<Box<dyn Fn() -> Option<u64> + Send + Sync>>,
    /// Optional timeline handle for MTTCG events.
    pub timeline: Option<rhetsim_core::time::TimelineHandle>,
    /// Stats of the most recent engine run, if any.
    pub last_stats: Option<crate::mttcg::MttcgStats>,
}

/// Lifecycle callbacks attached to a free-running scope so platform power
/// transitions can discard state and reload boot assets.
pub trait FreeRunningLifecycle: Send + Sync {
    /// Discard all scope state on power-off.
    fn power_off(&self, harts: &mut Vec<Box<dyn MttcgHart>>) -> Result<(), String>;
    /// Cold-boot the scope on power-on: reset state and reload assets.
    fn cold_boot(&self, harts: &mut Vec<Box<dyn MttcgHart>>) -> Result<(), String>;
}

/// Scheduler-owned progress state of one free-running scope.
struct FreeRunningState {
    spec: FreeRunningScope,
    /// Actual retired instructions accumulated across slices.
    retired_steps: u64,
    /// Last cumulative counter reported by the MTTCG engine, used to turn
    /// hart cumulative instruction counts into per-slice progress deltas.
    reported_steps: u64,
    /// The scope finished (halted, stopped, early marker or budget spent).
    completed: bool,
    /// Startup log emitted once per scope.
    logged_start: bool,
}

impl FreeRunningState {
    fn new(spec: FreeRunningScope) -> Self {
        Self {
            spec,
            retired_steps: 0,
            reported_steps: 0,
            completed: false,
            logged_start: false,
        }
    }
}

pub struct Scheduler {
    units: Vec<ScopedUnit>,
    state: SchedulerState,
    quantum_ns: u64,
    now_ns: u64,
    sync_buses: Vec<ScopedSyncBus>,
    auto_sync_buses: BTreeMap<u32, SyncBus>,
    timeline: Option<TimelineHandle>,
    /// Authoritative execution scopes, usually shared handles cloned from the
    /// realized platform. Standalone scheduler tests may create local scopes.
    scopes: Vec<ExecutionScope>,
    free_running: BTreeMap<u32, FreeRunningState>,
    lifecycles: BTreeMap<u32, Arc<dyn FreeRunningLifecycle>>,
}

fn run_free_running_slice(
    spec: &mut FreeRunningScope,
    limit: u64,
) -> Result<crate::mttcg::MttcgStats, String> {
    let harts = std::mem::take(&mut spec.harts);
    let (restored, result) = run_mttcg_boot(
        harts,
        Arc::clone(&spec.platform),
        spec.stop.clone(),
        limit,
        spec.interactive,
        &spec.config,
        spec.mode,
        &spec.tuning,
        &mut spec.console_out,
        &mut spec.all_output,
        spec.poll_io.as_deref(),
        spec.device_poll.as_deref(),
        spec.device_next_event.as_deref(),
        spec.timeline.clone(),
        Arc::clone(&spec.fence_epoch),
    );
    spec.harts = restored;
    let stats = result?;
    spec.last_stats = Some(crate::mttcg::MttcgStats {
        steps: stats.steps,
        idle_ticks: stats.idle_ticks,
        paused: stats.paused,
    });
    Ok(stats)
}

impl Scheduler {
    pub fn new(quantum_ns: u64) -> Self {
        Self {
            units: Vec::new(),
            state: SchedulerState::Idle,
            quantum_ns,
            now_ns: 0,
            sync_buses: Vec::new(),
            auto_sync_buses: BTreeMap::new(),
            timeline: None,
            scopes: Vec::new(),
            free_running: BTreeMap::new(),
            lifecycles: BTreeMap::new(),
        }
    }

    /// Attach a free-running MTTCG scope. The scope is registered in the
    /// `Created` state like any other and its units are skipped by the
    /// per-quantum unit loop.
    pub fn attach_free_running(&mut self, scope: u32, spec: FreeRunningScope) {
        self.add_scope(scope);
        self.free_running.insert(scope, FreeRunningState::new(spec));
    }

    /// Attach power lifecycle callbacks to a free-running scope.
    pub fn attach_lifecycle(&mut self, scope: u32, lifecycle: Arc<dyn FreeRunningLifecycle>) {
        self.lifecycles.insert(scope, lifecycle);
    }

    /// Whether `scope` has generic power lifecycle callbacks attached.
    pub fn has_lifecycle(&self, scope: u32) -> bool {
        self.lifecycles.contains_key(&scope)
    }

    /// Whether the scope is driven by the MTTCG engine.
    pub fn is_free_running(&self, scope: u32) -> bool {
        self.free_running.contains_key(&scope)
    }

    /// Whether any scope is driven by the free-running engine.
    pub fn has_free_running(&self) -> bool {
        !self.free_running.is_empty()
    }

    /// Whether any running free-running scope still has work to do.
    pub fn has_active_free_running(&self) -> bool {
        self.free_running.iter().any(|(scope, state)| {
            !state.completed
                && !state.spec.stop.load(Ordering::Acquire)
                && self.scope_is_executing(*scope)
        })
    }

    /// Whether a free-running scope finished its run.
    pub fn is_free_running_completed(&self, scope: u32) -> bool {
        self.free_running
            .get(&scope)
            .is_some_and(|state| state.completed)
    }

    /// Borrow a free-running scope spec (harts, console sinks, stop flag).
    pub fn free_running_scope(&self, scope: u32) -> Option<&FreeRunningScope> {
        self.free_running.get(&scope).map(|state| &state.spec)
    }

    /// Mutably borrow a free-running scope spec.
    pub fn free_running_scope_mut(&mut self, scope: u32) -> Option<&mut FreeRunningScope> {
        self.free_running
            .get_mut(&scope)
            .map(|state| &mut state.spec)
    }

    /// Clear completion and slice progress of a free-running scope (cold
    /// boot after a power cycle).
    pub fn reset_free_running_progress(&mut self, scope: u32) {
        if let Some(state) = self.free_running.get_mut(&scope) {
            state.retired_steps = 0;
            state.reported_steps = 0;
            state.completed = false;
            state.logged_start = false;
            state.spec.stop.store(false, Ordering::Release);
            state.spec.last_stats = None;
        }
    }

    /// Remove and return a free-running scope spec (harts, console sinks and
    /// stats) so the composition root can recover concrete harts after a run.
    pub fn take_free_running(&mut self, scope: u32) -> Option<FreeRunningScope> {
        self.free_running.remove(&scope).map(|state| state.spec)
    }

    /// Register a standalone scope in the `Created` state.
    pub fn add_scope(&mut self, scope: u32) {
        if self.scope_handle(scope).is_none() {
            self.scopes.push(ExecutionScope::new(
                scope,
                ExecutionScopeKind::Deterministic,
                ScopeOrigin::Domain(DomainPath::root()),
            ));
        }
    }

    /// Register an authoritative execution scope handle (shared with Platform).
    pub fn add_execution_scope(&mut self, scope: ExecutionScope) {
        if let Some(slot) = self.scope_handle_mut(scope.id()) {
            *slot = scope;
        } else {
            self.scopes.push(scope);
        }
    }

    /// Register a unit in a scope. A missing standalone scope is auto-created
    /// Running; an attached platform scope keeps its existing state.
    pub fn add_unit_in_scope(&mut self, scope: u32, unit: UnitArc) {
        if self.scope_handle(scope).is_none() {
            self.add_scope(scope);
            if let Some(handle) = self.scope_handle_mut(scope) {
                let _ = handle.start();
            }
        }
        self.units.push(ScopedUnit { scope, unit });
    }

    /// Attach a SyncBus to a scope. Only units in that scope are bound.
    pub fn attach_sync_bus_in_scope(&mut self, scope: u32, mut bus: SyncBus) {
        if self.scope_handle(scope).is_none() {
            self.add_scope(scope);
            if let Some(handle) = self.scope_handle_mut(scope) {
                let _ = handle.start();
            }
        }
        let units: Vec<UnitArc> = self
            .units
            .iter()
            .filter(|scoped| scoped.scope == scope)
            .map(|scoped| Arc::clone(&scoped.unit))
            .collect();
        bus.bind_units(&units);
        bus.set_timeline(self.timeline.clone());
        self.sync_buses.push(ScopedSyncBus { scope, bus });
    }

    /// Attach a deterministic timeline. It is shared with all SyncBuses.
    pub fn attach_timeline(&mut self, timeline: TimelineHandle) {
        self.timeline = Some(timeline.clone());
        for scoped in &mut self.sync_buses {
            scoped.bus.set_timeline(Some(timeline.clone()));
        }
        for bus in self.auto_sync_buses.values_mut() {
            bus.set_timeline(Some(timeline.clone()));
        }
    }

    /// The attached timeline, if any.
    pub fn timeline(&self) -> Option<&TimelineHandle> {
        self.timeline.as_ref()
    }

    /// Current simulation time in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// Set the starting simulation time.
    pub fn set_now_ns(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
    }

    /// First explicit SyncBus, else the first automatic bus.
    pub fn sync_bus(&self) -> Option<&SyncBus> {
        self.sync_buses
            .first()
            .map(|scoped| &scoped.bus)
            .or_else(|| self.auto_sync_buses.values().next())
    }

    /// All explicit SyncBuses.
    pub fn sync_buses(&self) -> impl Iterator<Item = &SyncBus> {
        self.sync_buses.iter().map(|scoped| &scoped.bus)
    }

    /// First explicit SyncBus attached to a scope, else its automatic bus.
    pub fn sync_bus_for_scope(&self, scope: u32) -> Option<&SyncBus> {
        self.sync_buses
            .iter()
            .find(|scoped| scoped.scope == scope)
            .map(|scoped| &scoped.bus)
            .or_else(|| self.auto_sync_buses.get(&scope))
    }

    pub fn state(&self) -> SchedulerState {
        self.state
    }

    fn scope_handle(&self, scope: u32) -> Option<&ExecutionScope> {
        self.scopes.iter().find(|handle| handle.id() == scope)
    }

    fn scope_handle_mut(&mut self, scope: u32) -> Option<&mut ExecutionScope> {
        self.scopes.iter_mut().find(|handle| handle.id() == scope)
    }

    fn scope_mut(&mut self, scope: u32) -> OmniResult<&mut ExecutionScope> {
        self.scope_handle_mut(scope)
            .ok_or_else(|| OmniError::UnitNotFound(format!("scope {scope}")))
    }

    /// Scope lifecycle state, if registered.
    pub fn scope_state(&self, scope: u32) -> Option<ScopeRunState> {
        self.scope_handle(scope).map(ExecutionScope::state)
    }

    fn notify_scope_pause(&self, scope: u32) -> OmniResult<()> {
        for scoped in &self.units {
            if scoped.scope != scope {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(backend) = unit.execution_backend() {
                if backend.supports_pause() {
                    backend.pause()?;
                }
            }
        }
        Ok(())
    }

    fn notify_scope_resume(&self, scope: u32) -> OmniResult<()> {
        for scoped in &self.units {
            if scoped.scope != scope {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(backend) = unit.execution_backend() {
                if backend.supports_pause() {
                    backend.resume()?;
                }
            }
        }
        Ok(())
    }

    /// Created -> Running.
    pub fn start_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.start()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Running.name()),
        );
        Ok(())
    }

    /// Running -> Paused.
    pub fn pause_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.pause()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Paused.name()),
        );
        self.notify_scope_pause(scope)?;
        Ok(())
    }

    /// Paused -> Running.
    pub fn resume_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.resume()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Running.name()),
        );
        self.notify_scope_resume(scope)?;
        Ok(())
    }

    /// Restart a Created/Stopped/Paused scope into Running (power-on after a
    /// power cycle or reset). Free-running progress is cleared; a scope that
    /// was Stopped cold-boots its harts/assets before running again.
    pub fn restart_scope(&mut self, scope: u32) -> OmniResult<()> {
        let previous = self
            .scope_state(scope)
            .ok_or_else(|| OmniError::UnitNotFound(format!("scope {scope}")))?;
        match previous {
            ScopeRunState::Created => self.scope_mut(scope)?.start()?,
            ScopeRunState::Stopped => self.scope_mut(scope)?.restart()?,
            ScopeRunState::Paused => self.scope_mut(scope)?.resume()?,
            ScopeRunState::Running => {
                return Err(OmniError::InvalidState(format!(
                    "scope {scope}: {} -> {}",
                    previous.name(),
                    ScopeRunState::Running.name()
                )));
            }
        }
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Running.name()),
        );
        self.reset_free_running_progress(scope);
        if previous == ScopeRunState::Stopped {
            if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                if let Some(state) = self.free_running.get_mut(&scope) {
                    lifecycle
                        .cold_boot(&mut state.spec.harts)
                        .map_err(OmniError::InvalidState)?;
                }
            }
        }
        self.notify_scope_resume(scope)?;
        Ok(())
    }

    /// Stop a scope without firing power-off lifecycle hooks (used for run
    /// teardown, where the realized platform is still inspected afterwards).
    pub fn stop_scope_preserving_state(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.stop()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Stopped.name()),
        );
        Ok(())
    }

    /// Any non-stopped state -> Stopped. A running free-running scope
    /// discards its state on power-off.
    pub fn stop_scope(&mut self, scope: u32) -> OmniResult<()> {
        let previous = self
            .scope_state(scope)
            .ok_or_else(|| OmniError::UnitNotFound(format!("scope {scope}")))?;
        self.scope_mut(scope)?.stop()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Stopped.name()),
        );
        if previous != ScopeRunState::Stopped {
            if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                if let Some(state) = self.free_running.get_mut(&scope) {
                    lifecycle
                        .power_off(&mut state.spec.harts)
                        .map_err(OmniError::InvalidState)?;
                }
            }
        }
        Ok(())
    }

    /// Run free-running lifecycle side effects after a platform power action
    /// already changed the shared scope state from `previous` to its current
    /// state. Ordinary pause/resume transitions need no extra work.
    pub fn sync_scope_power_transition(
        &mut self,
        scope: u32,
        previous: ScopeRunState,
    ) -> OmniResult<()> {
        let Some(current) = self.scope_state(scope) else {
            return Ok(());
        };
        if previous == current {
            return Ok(());
        }
        if current == ScopeRunState::Stopped {
            if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                if let Some(state) = self.free_running.get_mut(&scope) {
                    lifecycle
                        .power_off(&mut state.spec.harts)
                        .map_err(OmniError::InvalidState)?;
                }
            }
            return Ok(());
        }
        match (previous, current) {
            (ScopeRunState::Stopped, ScopeRunState::Running)
            | (ScopeRunState::Created, ScopeRunState::Running) => {
                self.reset_free_running_progress(scope);
                if previous == ScopeRunState::Stopped {
                    if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                        if let Some(state) = self.free_running.get_mut(&scope) {
                            lifecycle
                                .cold_boot(&mut state.spec.harts)
                                .map_err(OmniError::InvalidState)?;
                        }
                    }
                }
                self.notify_scope_resume(scope)?;
            }
            (ScopeRunState::Paused, ScopeRunState::Running) => {
                self.notify_scope_resume(scope)?;
            }
            (ScopeRunState::Running, ScopeRunState::Paused) => {
                self.notify_scope_pause(scope)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Cold-boot a free-running scope after an in-place reset: clear slice
    /// progress and discard/reload its backend state through the lifecycle.
    pub fn cold_boot_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.reset_free_running_progress(scope);
        if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
            if let Some(state) = self.free_running.get_mut(&scope) {
                lifecycle
                    .cold_boot(&mut state.spec.harts)
                    .map_err(OmniError::InvalidState)?;
            }
        }
        Ok(())
    }

    pub fn units_count(&self) -> usize {
        self.units.len()
    }

    /// Execute one quantum on every unit in a running scope.
    pub fn run_quantum(&mut self, quantum_ns: u64) -> OmniResult<SchedulerStats> {
        self.run_quantum_with_slice(quantum_ns, FREE_RUNNING_SLICE_STEPS)
    }

    /// Execute one quantum with an explicit free-running instruction slice.
    pub fn run_quantum_with_slice(
        &mut self,
        quantum_ns: u64,
        slice_steps: u64,
    ) -> OmniResult<SchedulerStats> {
        let quantum_ns = quantum_ns.max(1);
        if !self.any_scope_running() {
            return Ok(SchedulerStats {
                units_count: self.units.len(),
                ..Default::default()
            });
        }
        self.state = SchedulerState::Running;
        let mut stats = SchedulerStats {
            units_count: self.units.len(),
            ..Default::default()
        };

        // Free-running scopes execute one bounded engine slice per quantum,
        // concurrently across scopes. Every slice returns the harts to its
        // spec, so the scheduler and platform hooks can inspect or power
        // cycle scopes between quanta.
        let executing: Vec<u32> = self
            .free_running
            .iter()
            .filter(|(scope, state)| !state.completed && self.scope_is_executing(**scope))
            .map(|(scope, _)| *scope)
            .collect();
        let mut first_error: Option<String> = None;
        if !executing.is_empty() {
            let results: Vec<FreeRunningSliceResult> = std::thread::scope(|threads| {
                let mut handles = Vec::new();
                for (scope, state) in self.free_running.iter_mut() {
                    if !executing.contains(scope) || state.completed {
                        continue;
                    }
                    let remaining = if state.spec.max_steps == 0 {
                        u64::MAX
                    } else {
                        state.spec.max_steps.saturating_sub(state.retired_steps)
                    };
                    let budget = slice_steps.max(1).min(remaining);
                    if budget == 0 {
                        state.completed = true;
                        continue;
                    }
                    let limit = state.reported_steps.saturating_add(budget);
                    if !state.logged_start {
                        state.logged_start = true;
                        tracing::info!(
                            target: "boot",
                            "MTTCG: {} free-running harts, mode={}, clock={}, slice={} instructions",
                            state.spec.platform.num_harts(),
                            state.spec.mode.as_str(),
                            state.spec.config.clock.as_str(),
                            state.spec.config.slice
                        );
                    }
                    let spec = &mut state.spec;
                    handles.push((
                        *scope,
                        limit,
                        threads.spawn(move || run_free_running_slice(spec, limit)),
                    ));
                }
                handles
                    .into_iter()
                    .map(|(scope, limit, handle)| (scope, limit, handle.join()))
                    .collect()
            });
            let mut machine_stop = false;
            for (scope, limit, joined) in results {
                let Some(state) = self.free_running.get_mut(&scope) else {
                    continue;
                };
                match joined {
                    Ok(Ok(stats)) => {
                        let reported = stats.steps;
                        let delta = reported.saturating_sub(state.reported_steps);
                        state.reported_steps = state.reported_steps.max(reported);
                        state.retired_steps = state.retired_steps.saturating_add(delta);
                        let stop_set = state.spec.stop.load(Ordering::Acquire);
                        let all_halted = !state.spec.harts.is_empty()
                            && state.spec.harts.iter().all(|hart| hart.is_halted());
                        let budget_spent = state.spec.max_steps != 0
                            && state.retired_steps >= state.spec.max_steps;
                        let reached_limit = reported >= limit;
                        if all_halted {
                            state.completed = true;
                        } else if stop_set || budget_spent {
                            state.completed = true;
                            machine_stop = true;
                        } else if stats.paused || reached_limit {
                            // Slice/idle budget reached; continue in the next
                            // quantum so platform hooks stay responsive.
                        } else {
                            // The engine returned early (init marker, no wake
                            // source, ...): the machine is done.
                            state.completed = true;
                            machine_stop = true;
                        }
                    }
                    Ok(Err(error)) => {
                        state.completed = true;
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                    Err(_) => {
                        state.completed = true;
                        if first_error.is_none() {
                            first_error = Some("free-running scope thread panicked".to_string());
                        }
                    }
                }
            }
            if machine_stop {
                for state in self.free_running.values_mut() {
                    state.spec.stop.store(true, Ordering::Release);
                    state.completed = true;
                }
            }
        }
        if let Some(error) = first_error {
            return Err(OmniError::Internal(error));
        }

        for scoped in &self.units {
            if !self.scope_is_executing(scoped.scope) {
                continue;
            }
            if self.free_running.contains_key(&scoped.scope) {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(backend) = unit.execution_backend() {
                let consumed = backend.exec(quantum_ns)?;
                stats.total_ns_elapsed += consumed;
            }
        }

        stats.quanta_executed = 1;
        self.now_ns = self.now_ns.saturating_add(quantum_ns);
        self.record_observed(
            "scheduler.quantum",
            format!(
                "budget={} consumed={} now={}",
                quantum_ns, stats.total_ns_elapsed, self.now_ns
            ),
        );
        Ok(stats)
    }

    /// Run the simulation for `total_ns`.
    pub fn run(&mut self, total_ns: u64, quantum_ns: u64) -> OmniResult<SchedulerStats> {
        let quantum_ns = quantum_ns.max(1);
        if !self.any_scope_running() {
            self.record_observed(
                "scheduler.start",
                format!("mode=idle total_ns={} quantum_ns={}", total_ns, quantum_ns),
            );
            let stats = SchedulerStats {
                units_count: self.units.len(),
                ..Default::default()
            };
            self.record_observed("scheduler.stop", "mode=idle elapsed=0 quanta=0".to_string());
            return Ok(stats);
        }

        let bus_timed = if self.free_running.is_empty() {
            self.any_clocked_bus_timed()
        } else {
            false
        };
        let timed = bus_timed
            || if self.free_running.is_empty() {
                self.has_timed_units()?
            } else {
                false
            };
        let mode = if timed { "event" } else { "quantum" };
        self.record_observed(
            "scheduler.start",
            format!(
                "mode={} total_ns={} quantum_ns={} units={} now={}",
                mode,
                total_ns,
                quantum_ns,
                self.units.len(),
                self.now_ns
            ),
        );

        let result = if timed {
            self.ensure_auto_buses(quantum_ns)
                .and_then(|()| self.run_event_driven(total_ns, quantum_ns))
        } else {
            self.run_quantum_loop(total_ns, quantum_ns)
        };

        match &result {
            Ok(stats) => self.record_observed(
                "scheduler.stop",
                format!(
                    "mode={} elapsed={} quanta={} now={}",
                    mode, stats.total_ns_elapsed, stats.quanta_executed, self.now_ns
                ),
            ),
            Err(error) => {
                self.record_observed("scheduler.error", format!("mode={mode} error={error}"))
            }
        }
        result
    }

    /// Run using the default quantum configured at construction.
    pub fn run_default(&mut self, total_ns: u64) -> OmniResult<SchedulerStats> {
        self.run(total_ns, self.quantum_ns)
    }

    pub fn pause(&mut self) {
        self.state = SchedulerState::Paused;
    }

    /// Clear a global pause.
    pub fn resume(&mut self) {
        if self.state == SchedulerState::Paused {
            self.state = SchedulerState::Idle;
        }
    }

    pub fn stop(&mut self) {
        self.state = SchedulerState::Terminated;
    }

    fn any_scope_running(&self) -> bool {
        self.scopes
            .iter()
            .any(|handle| handle.state().is_executing())
    }

    fn scope_is_executing(&self, scope: u32) -> bool {
        self.scope_handle(scope)
            .is_some_and(|handle| handle.state().is_executing())
    }

    fn scope_is_clocked(&self, scope: u32) -> bool {
        self.scope_handle(scope)
            .is_some_and(|handle| handle.state().is_clocked())
    }

    fn any_clocked_bus_timed(&self) -> bool {
        self.sync_buses.iter().any(|scoped| {
            self.scope_is_clocked(scoped.scope) && scoped.bus.has_timed_participants()
        })
    }

    fn has_timed_units(&mut self) -> OmniResult<bool> {
        for scoped in &self.units {
            if !self.scope_is_clocked(scoped.scope) {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(model) = unit.timing_model() {
                if model.timing_kind() != TimingKind::Untimed {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn ensure_auto_buses(&mut self, quantum_ns: u64) -> OmniResult<()> {
        let scopes: Vec<u32> = self
            .scopes
            .iter()
            .filter(|handle| handle.state().is_clocked())
            .map(|handle| handle.id())
            .collect();

        for scope in scopes {
            if self.auto_sync_buses.contains_key(&scope) {
                continue;
            }
            let explicit_timed = self
                .sync_buses
                .iter()
                .any(|bus| bus.scope == scope && bus.bus.has_timed_participants());
            if explicit_timed {
                continue;
            }

            let explicit_ids: HashSet<UnitId> = self
                .sync_buses
                .iter()
                .filter(|bus| bus.scope == scope)
                .flat_map(|bus| bus.bus.participants.iter().map(|part| part.unit_id.clone()))
                .collect();
            let mut timed_units = Vec::new();
            for scoped in &self.units {
                if scoped.scope != scope {
                    continue;
                }
                let timed = {
                    let mut unit = scoped.unit.lock_or_recover();
                    let id = unit.id().clone();
                    if explicit_ids.contains(&id) {
                        false
                    } else {
                        unit.timing_model()
                            .map(|model| model.timing_kind() != TimingKind::Untimed)
                            .unwrap_or(false)
                    }
                };
                if timed {
                    timed_units.push(Arc::clone(&scoped.unit));
                }
            }
            if timed_units.is_empty() {
                continue;
            }

            let id = if scope == 0 {
                "scheduler-sync".to_string()
            } else {
                format!("scheduler-sync-{scope}")
            };
            let mut bus = SyncBus::new(id, quantum_ns);
            for unit in timed_units {
                bus.add_unit(unit);
            }
            bus.set_timeline(self.timeline.clone());
            self.auto_sync_buses.insert(scope, bus);
        }
        Ok(())
    }

    /// Record a canonical scheduler lifecycle event at the current time.
    fn record(&self, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            {
                let mut timeline = timeline.lock_or_recover();
                timeline.record(self.now_ns, ClockDomain::Sim, kind, detail);
            }
        }
    }

    /// Record slice/quantum scheduling telemetry outside the canonical digest.
    fn record_observed(&self, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            {
                let mut timeline = timeline.lock_or_recover();
                timeline.record_observed(self.now_ns, ClockDomain::Sim, kind, detail);
            }
        }
    }

    fn max_clocked_bus_time(&self) -> u64 {
        self.sync_buses
            .iter()
            .filter(|scoped| self.scope_is_clocked(scoped.scope))
            .map(|scoped| scoped.bus.current_time_ns())
            .chain(
                self.auto_sync_buses
                    .iter()
                    .filter(|(scope, _)| self.scope_is_clocked(**scope))
                    .map(|(_, bus)| bus.current_time_ns()),
            )
            .max()
            .unwrap_or(0)
    }

    fn next_clocked_event(&self) -> Option<u64> {
        self.sync_buses
            .iter()
            .filter(|scoped| self.scope_is_clocked(scoped.scope))
            .filter_map(|scoped| scoped.bus.next_event_ns())
            .chain(
                self.auto_sync_buses
                    .iter()
                    .filter(|(scope, _)| self.scope_is_clocked(**scope))
                    .filter_map(|(_, bus)| bus.next_event_ns()),
            )
            .min()
    }

    fn advance_clocked_buses(&mut self, target: u64) -> OmniResult<()> {
        let scopes = &self.scopes;
        for scoped in &mut self.sync_buses {
            if scopes
                .iter()
                .find(|handle| handle.id() == scoped.scope)
                .is_some_and(|handle| handle.state().is_clocked())
                && scoped.bus.current_time_ns() <= target
            {
                scoped.bus.advance_to(target)?;
            }
        }
        for (scope, bus) in &mut self.auto_sync_buses {
            if scopes
                .iter()
                .find(|handle| handle.id() == *scope)
                .is_some_and(|handle| handle.state().is_clocked())
                && bus.current_time_ns() <= target
            {
                bus.advance_to(target)?;
            }
        }
        Ok(())
    }

    fn run_event_driven(&mut self, total_ns: u64, quantum_ns: u64) -> OmniResult<SchedulerStats> {
        if self.state == SchedulerState::Terminated {
            return Ok(SchedulerStats {
                total_ns_elapsed: 0,
                quanta_executed: 0,
                units_count: self.units.len(),
            });
        }
        self.state = SchedulerState::Running;
        let start = self.now_ns.max(self.max_clocked_bus_time());
        self.advance_clocked_buses(start)?;
        self.now_ns = start;
        let deadline = start.saturating_add(total_ns);

        // Clone the handle so per-step recording does not borrow all of `self`
        // while the SyncBus fields are mutably borrowed.
        let timeline = self.timeline.clone();
        let record = move |time_ns: u64, kind: &str, detail: String| {
            if let Some(timeline) = &timeline {
                {
                    let mut timeline = timeline.lock_or_recover();
                    timeline.record_observed(time_ns, ClockDomain::Sim, kind, detail);
                }
            }
        };

        let mut events = 0u64;
        let mut idle = 0u32;
        while self.now_ns < deadline {
            let now = self.now_ns;
            let target = match self.next_clocked_event() {
                Some(event) if event > now => event.min(deadline),
                Some(_) => now,
                None => deadline,
            };

            if target > now {
                Self::step_untimed_units(&self.units, &self.scopes, quantum_ns, target - now)?;
                self.advance_clocked_buses(target)?;
                self.now_ns = target;
                record(
                    target,
                    "scheduler.advance",
                    format!("from={now} to={target}"),
                );
                events += 1;
                idle = 0;
            } else {
                self.advance_clocked_buses(now)?;
                record(now, "scheduler.event", format!("due={now}"));
                events += 1;
                idle += 1;
                if idle > 1024 {
                    self.state = SchedulerState::Idle;
                    return Err(OmniError::Internal(format!(
                        "scheduler: timed participant made no progress at {now} ns"
                    )));
                }
            }
        }

        self.advance_clocked_buses(deadline)?;
        self.now_ns = deadline;
        self.state = SchedulerState::Idle;
        Ok(SchedulerStats {
            total_ns_elapsed: deadline - start,
            quanta_executed: events,
            units_count: self.units.len(),
        })
    }

    /// Step untimed executable units in running scopes up to `budget`.
    fn step_untimed_units(
        units: &[ScopedUnit],
        scopes: &[ExecutionScope],
        quantum_ns: u64,
        budget: u64,
    ) -> OmniResult<u64> {
        if budget == 0 {
            return Ok(0);
        }

        let executes = |scope: u32| {
            scopes
                .iter()
                .find(|handle| handle.id() == scope)
                .is_some_and(|handle| handle.state().is_executing())
        };
        let mut has_untimed = false;
        for scoped in units {
            if !executes(scoped.scope) {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            let timed = unit
                .timing_model()
                .map(|model| model.timing_kind() != TimingKind::Untimed)
                .unwrap_or(false);
            if !timed && unit.execution_backend().is_some() {
                has_untimed = true;
                break;
            }
        }
        if !has_untimed {
            return Ok(0);
        }

        let quantum = quantum_ns.max(1);
        let mut remaining = budget;
        while remaining > 0 {
            let chunk = remaining.min(quantum);
            for scoped in units {
                if !executes(scoped.scope) {
                    continue;
                }
                let mut unit = scoped.unit.lock_or_recover();
                let timed = unit
                    .timing_model()
                    .map(|model| model.timing_kind() != TimingKind::Untimed)
                    .unwrap_or(false);
                if timed {
                    continue;
                }
                if let Some(backend) = unit.execution_backend() {
                    backend.exec(chunk)?;
                }
            }
            remaining -= chunk;
        }
        Ok(budget)
    }

    fn run_quantum_loop(&mut self, total_ns: u64, quantum_ns: u64) -> OmniResult<SchedulerStats> {
        let quantum_ns = quantum_ns.max(1);
        let mut aggregate = SchedulerStats {
            units_count: self.units.len(),
            ..Default::default()
        };
        let mut remaining = total_ns;

        while remaining > 0 {
            if self.state == SchedulerState::Terminated {
                break;
            }
            let budget = remaining.min(quantum_ns);
            let step = self.run_quantum(budget)?;
            aggregate.total_ns_elapsed += step.total_ns_elapsed;
            aggregate.quanta_executed += 1;
            remaining = remaining.saturating_sub(budget);
        }

        self.state = SchedulerState::Idle;
        Ok(aggregate)
    }
}
