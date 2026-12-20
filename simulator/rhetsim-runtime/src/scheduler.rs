//! Scheduler — scope-gated round-robin execution driver for executable Units,
//! with an event-driven mode for timed participants.

use crate::clock::SimClock;
use crate::mttcg::{MttcgConfig, MttcgMode, MttcgTuning};
use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::Unit;
use rhetsim_kit::{ExecutionScope, ExecutionScopeState};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

mod event_driven;
mod free_running;
mod run;
mod scope;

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
    clock: SimClock,
    sync_buses: Vec<ScopedSyncBus>,
    auto_sync_buses: BTreeMap<u32, SyncBus>,
    timeline: Option<TimelineHandle>,
    /// Authoritative execution scopes, usually shared handles cloned from the
    /// realized platform. Standalone scheduler tests may create local scopes.
    scopes: Vec<ExecutionScope>,
    free_running: BTreeMap<u32, FreeRunningState>,
    lifecycles: BTreeMap<u32, Arc<dyn FreeRunningLifecycle>>,
}

impl Scheduler {
    pub fn new(quantum_ns: u64) -> Self {
        Self::with_clock(quantum_ns, SimClock::new())
    }

    /// Create a scheduler driven by an existing shared simulation clock.
    pub fn with_clock(quantum_ns: u64, clock: SimClock) -> Self {
        Self {
            units: Vec::new(),
            state: SchedulerState::Idle,
            quantum_ns,
            clock,
            sync_buses: Vec::new(),
            auto_sync_buses: BTreeMap::new(),
            timeline: None,
            scopes: Vec::new(),
            free_running: BTreeMap::new(),
            lifecycles: BTreeMap::new(),
        }
    }

    /// The scheduler's authoritative simulation clock.
    pub fn clock(&self) -> &SimClock {
        &self.clock
    }
}
