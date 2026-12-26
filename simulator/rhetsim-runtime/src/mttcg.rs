//! Opt-in multi-threaded guest-hart execution (MTTCG).
//!
//! The engine is ISA- and platform-agnostic. A [`MttcgHart`] owns one guest
//! hart; a [`MttcgPlatform`] provides the shared timer, interrupt controller
//! and console hooks; [`MttcgTuning`] carries the timebase and idle policy.
//! The CLI (or another host) implements the traits for its concrete CPU and
//! device models.

use rhetsim_core::sync::{CondvarExt, MutexExt};
use rhetsim_core::time::{ClockDomain, TimelineHandle};
use rhetsim_core::wake::WakeHook;
use std::any::Any;
use std::io::Write as IoWrite;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Instructions a hart executes between scheduling bookkeeping updates.
pub const DEFAULT_SLICE: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MttcgMode {
    /// All guest accesses go through the locked MemBus/Dram path.
    Safe,
}

impl MttcgMode {
    pub fn as_str(self) -> &'static str {
        match self {
            MttcgMode::Safe => "safe",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MttcgClock {
    /// Virtual time advances by the sum of retired instructions across harts.
    Aggregate,
    /// Virtual time advances by the per-slice retired count divided by the
    /// number of running harts. Gives the shared timer roughly one tick per
    /// instruction of an average hart instead of scaling with the hart count,
    /// while staying monotonic for harts that fall behind.
    Div,
}

impl MttcgClock {
    pub fn as_str(self) -> &'static str {
        match self {
            MttcgClock::Aggregate => "aggregate",
            MttcgClock::Div => "div",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MttcgConfig {
    pub enabled: bool,
    pub mode: Option<MttcgMode>,
    pub clock: MttcgClock,
    pub slice: u64,
}

impl MttcgConfig {
    /// Resolve the effective MTTCG memory mode.
    ///
    /// The former direct-DRAM fast path was removed: MTTCG harts run on
    /// independent host threads, so every guest access stays on the locked
    /// MemBus/Dram path and the only supported mode is `Safe`.
    pub fn effective_mode(&self, _jit_enabled: bool) -> MttcgMode {
        MttcgMode::Safe
    }
}

/// Platform timebase and idle policy for the MTTCG engine.
#[derive(Clone, Debug)]
pub struct MttcgTuning {
    /// Timer ticks per second (the guest `timebase-frequency`).
    pub timebase_hz: u64,
    /// Interactive idle slice.
    pub idle_slice_ticks: u64,
    /// Batch idle jump cap.
    pub idle_batch_jump: u64,
    /// Timer deadlines further out than this are treated as "no timer".
    pub idle_horizon_ticks: u64,
    /// Safety bound on consecutive capped batch fast-forwards.
    pub idle_batch_rounds: u64,
    /// Guest marker that ends a batch run early.
    pub init_marker: Vec<u8>,
    /// Whether a batch run stops as soon as `init_marker` appears.
    pub early_stop_on_init: bool,
}

impl MttcgTuning {
    /// Convert guest timer ticks to nanoseconds on this timebase.
    ///
    /// Uses a `u128` intermediate so non-divisible timebases do not truncate
    /// the nanosecond-per-tick ratio before multiplication.
    pub fn ticks_to_ns(&self, ticks: u64) -> u64 {
        let hz = u128::from(self.timebase_hz.max(1));
        let ns = u128::from(ticks).saturating_mul(1_000_000_000) / hz;
        ns.min(u128::from(u64::MAX)) as u64
    }

    fn sleep_ticks(&self, ticks: u64) {
        let hz = self.timebase_hz.max(1);
        std::thread::sleep(Duration::from_secs_f64(ticks as f64 / hz as f64));
    }
}

pub use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};

pub struct MttcgStats {
    pub steps: u64,
    pub idle_ticks: u64,
    /// The engine returned early for a platform hook deadline or idle slice;
    /// guest execution can resume in the next scheduler quantum.
    pub paused: bool,
    /// Instructions reported beyond the reserved slice budget by a backend
    /// that ignored its exec budget (should be zero for compliant backends).
    pub overrun: u64,
}

const HART_RUNNING: u8 = 0;
const HART_PARKED: u8 = 1;
const HART_HALTED: u8 = 2;

/// Per-hart state published to the idle manager. The worker owns the hart and
/// updates these after every slice; the main thread only reads them.
struct HartStatus {
    state: AtomicU8,
    pc: AtomicU64,
    steps: AtomicU64,
}

impl HartStatus {
    fn new() -> Self {
        Self {
            state: AtomicU8::new(HART_RUNNING),
            pc: AtomicU64::new(0),
            steps: AtomicU64::new(0),
        }
    }

    fn publish<H: MttcgHart + ?Sized>(&self, hart: &H, parked: bool) {
        self.pc.store(hart.pc(), Ordering::Relaxed);
        self.steps.store(hart.insn_count(), Ordering::Relaxed);
        let state = if hart.is_halted() {
            HART_HALTED
        } else if parked {
            HART_PARKED
        } else {
            HART_RUNNING
        };
        self.state.store(state, Ordering::Release);
    }
}

struct HubState {
    parked: Vec<bool>,
    deadlines: Vec<u64>,
    active: Vec<bool>,
    min_deadline: u64,
    wake_generation: u64,
}

impl HubState {
    fn recompute_min(&mut self) {
        self.min_deadline = self
            .parked
            .iter()
            .zip(self.deadlines.iter())
            .filter(|(parked, _)| **parked)
            .map(|(_, deadline)| *deadline)
            .min()
            .unwrap_or(u64::MAX);
    }
}

fn all_parked_locked(state: &HubState, statuses: &[Arc<HartStatus>]) -> bool {
    for (hart, status) in statuses.iter().enumerate() {
        if status.state.load(Ordering::Acquire) == HART_HALTED {
            continue;
        }
        if !state.parked[hart] {
            return false;
        }
    }
    true
}

enum ParkResult {
    Woke,
    Stop,
    Failed,
}

/// Park/unpark rendezvous between the hart workers and the idle manager.
///
/// The hub mutex never nests a device lock: workers compute their deadlines
/// before calling `park`, and the idle manager only reads atomics while
/// holding it.
struct WakeHub {
    clock: Arc<AtomicU64>,
    clock_mode: MttcgClock,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    state: Mutex<HubState>,
    cv: Condvar,
}

impl WakeHub {
    fn new(
        num_harts: usize,
        initial_active: Vec<bool>,
        clock: Arc<AtomicU64>,
        clock_mode: MttcgClock,
        stop: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
    ) -> Self {
        let mut active = initial_active;
        active.resize(num_harts, false);
        Self {
            clock,
            clock_mode,
            stop,
            failed,
            state: Mutex::new(HubState {
                parked: vec![false; num_harts],
                deadlines: vec![u64::MAX; num_harts],
                active,
                min_deadline: u64::MAX,
                wake_generation: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn set_hart_active(&self, hart: usize, active: bool) {
        let mut state = self.state.lock_or_recover();
        if let Some(slot) = state.active.get_mut(hart) {
            *slot = active;
        }
    }

    fn active_harts(&self) -> u64 {
        let state = self.state.lock_or_recover();
        let active = state.active.iter().filter(|active| **active).count();
        active.max(1) as u64
    }

    fn generation(&self) -> u64 {
        self.state.lock_or_recover().wake_generation
    }

    fn notify(&self) {
        // Hold the mutex while notifying; waiters use the same mutex for their
        // predicate check, which rules out a lost wakeup. The generation bump
        // also covers wakes delivered between a hart's interrupt poll and park.
        let mut state = self.state.lock_or_recover();
        state.wake_generation = state.wake_generation.wrapping_add(1);
        self.cv.notify_all();
    }

    fn min_deadline(&self) -> u64 {
        let state = self.state.lock_or_recover();
        state.min_deadline
    }

    /// Sleep until notified (for example by a worker finishing its budget) or
    /// until `dur` elapses. Used by the supervisor so quantum completion wakes
    /// it immediately instead of waiting out the safety-poll interval.
    fn wait_timeout(&self, dur: Duration) {
        let state = self.state.lock_or_recover();
        let _ = self.cv.wait_timeout_or_recover(state, dur);
    }

    /// (all non-halted harts parked, earliest parked deadline)
    fn snapshot(&self, statuses: &[Arc<HartStatus>]) -> (bool, u64) {
        let state = self.state.lock_or_recover();
        (all_parked_locked(&state, statuses), state.min_deadline)
    }

    /// Advance the shared clock only if every non-halted hart is still parked
    /// and the platform still allows idle advancement.
    /// The check and the increment happen under the hub lock, and shared
    /// platforms perform their group check/advance atomically while it is
    /// held.
    fn idle_advance(
        &self,
        advance: u64,
        statuses: &[Arc<HartStatus>],
        platform: &dyn MttcgPlatform,
    ) -> bool {
        let state = self.state.lock_or_recover();
        if !all_parked_locked(&state, statuses) {
            return false;
        }
        if !platform.try_advance_idle_clock(advance) {
            return false;
        }
        self.cv.notify_all();
        true
    }

    fn park(&self, hart: usize, deadline: u64, observed_generation: u64) -> ParkResult {
        let mut state = self.state.lock_or_recover();
        state.parked[hart] = true;
        state.deadlines[hart] = deadline;
        state.recompute_min();
        let result = if self.stop.load(Ordering::Acquire) {
            ParkResult::Stop
        } else if self.failed.load(Ordering::Acquire) {
            ParkResult::Failed
        } else if state.wake_generation != observed_generation {
            // A device wake hint arrived after the caller snapshotted the
            // generation (and possibly after its interrupt poll). Return so
            // the caller re-polls without sleeping.
            ParkResult::Woke
        } else if deadline != u64::MAX && self.clock.load(Ordering::Acquire) >= deadline {
            ParkResult::Woke
        } else {
            let (guard, _) = self
                .cv
                .wait_timeout_or_recover(state, Duration::from_millis(5));
            state = guard;
            // Any notification or the safety timeout is a wake hint; the
            // caller re-polls its interrupt lines and re-parks if needed.
            ParkResult::Woke
        };
        state.parked[hart] = false;
        state.deadlines[hart] = u64::MAX;
        state.recompute_min();
        result
    }
}

fn record_failure(
    failure: &Mutex<Option<String>>,
    failed: &AtomicBool,
    stop: &AtomicBool,
    hub: &WakeHub,
    msg: &str,
) {
    {
        let mut slot = failure.lock_or_recover();
        if slot.is_none() {
            *slot = Some(msg.to_string());
        }
    }
    failed.store(true, Ordering::Release);
    stop.store(true, Ordering::Release);
    hub.notify();
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "hart thread panicked".to_string()
    }
}

struct WorkerContext<'a, P: MttcgPlatform + ?Sized> {
    slice: u64,
    platform: &'a P,
    hub: &'a WakeHub,
    idle_horizon: u64,
    stop: &'a AtomicBool,
    failed: &'a AtomicBool,
    failure: &'a Mutex<Option<String>>,
    /// Aggregate retired-instruction budget for one engine slice.
    budget: Arc<SliceBudget>,
    limited: bool,
}

#[derive(Default)]
struct SliceBudgetState {
    remaining: u64,
    in_flight: u64,
    overrun: u64,
}

/// Aggregate instruction budget shared by the harts of one MTTCG slice.
///
/// A worker reserves a chunk before `exec` and commits the instructions it
/// actually retired afterwards; unused budget is returned. Reservations keep
/// the aggregate exact while the `in_flight` count prevents a sibling from
/// treating a transient zero (while another hart is still executing) as the
/// end of the slice.
struct SliceBudget {
    state: Mutex<SliceBudgetState>,
    cv: Condvar,
}

impl SliceBudget {
    fn new(remaining: u64) -> Self {
        Self {
            state: Mutex::new(SliceBudgetState {
                remaining,
                in_flight: 0,
                overrun: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn reserve(&self, max_slice: u64) -> Option<Reservation<'_>> {
        let mut state = self.state.lock_or_recover();
        loop {
            if state.remaining == 0 {
                if state.in_flight == 0 {
                    return None;
                }
                state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let take = max_slice.min(state.remaining);
            if take == 0 {
                return None;
            }
            state.remaining -= take;
            state.in_flight += 1;
            return Some(Reservation {
                budget: self,
                reserved: take,
                committed: false,
            });
        }
    }

    fn commit(&self, reserved: u64, used: u64) {
        let mut state = self.state.lock_or_recover();
        state.in_flight -= 1;
        if used > reserved {
            state.overrun = state.overrun.saturating_add(used - reserved);
        }
        state.remaining += reserved.saturating_sub(used);
        self.cv.notify_all();
    }

    fn exhausted(&self) -> bool {
        let state = self.state.lock_or_recover();
        state.remaining == 0 && state.in_flight == 0
    }

    fn overrun(&self) -> u64 {
        self.state.lock_or_recover().overrun
    }
}

/// One worker's reserved chunk of the slice budget. Dropping it uncommitted
/// (for example during an unwind from `exec`) returns the whole chunk so the
/// sibling workers cannot wait forever for the in-flight reservation.
struct Reservation<'a> {
    budget: &'a SliceBudget,
    reserved: u64,
    committed: bool,
}

impl Reservation<'_> {
    fn amount(&self) -> u64 {
        self.reserved
    }

    fn commit(mut self, used: u64) {
        self.budget.commit(self.reserved, used);
        self.committed = true;
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.budget.commit(self.reserved, 0);
        }
    }
}

fn worker_loop<P: MttcgPlatform + ?Sized>(
    mut cpu: Box<dyn MttcgHart>,
    hart: usize,
    status: &HartStatus,
    ctx: &WorkerContext<'_, P>,
) -> Box<dyn MttcgHart> {
    let slice = ctx.slice;
    let platform = ctx.platform;
    let hub = ctx.hub;
    let idle_horizon = ctx.idle_horizon;
    let stop = ctx.stop;
    let failed = ctx.failed;
    let failure = ctx.failure;
    status.publish(&*cpu, false);
    loop {
        if stop.load(Ordering::Acquire) || failed.load(Ordering::Acquire) {
            break;
        }
        if cpu.is_halted() {
            break;
        }
        if cpu.is_waiting_for_interrupt() {
            // Snapshot the wake generation before polling interrupt lines:
            // a wake hint delivered between this poll and park is detected by
            // the generation mismatch instead of sleeping for the safety poll.
            let generation = hub.generation();
            cpu.sync_interrupts();
            if !cpu.wake_from_wfi() {
                let deadline = cpu.wake_deadline(idle_horizon);
                if deadline == u64::MAX && !cpu.has_external_wake_source() {
                    // No enabled wake source: WFI is architecturally a NOP.
                    cpu.resume_from_wfi();
                } else {
                    status.publish(&*cpu, true);
                    hub.set_hart_active(hart, false);
                    match hub.park(hart, deadline, generation) {
                        ParkResult::Stop | ParkResult::Failed => break,
                        ParkResult::Woke => {
                            cpu.sync_interrupts();
                            let woken = cpu.wake_from_wfi();
                            if woken || !cpu.is_waiting_for_interrupt() {
                                hub.set_hart_active(hart, true);
                            }
                        }
                    }
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if cpu.is_waiting_for_interrupt() {
                        continue;
                    }
                }
            }
        }

        hub.set_hart_active(hart, true);
        status.publish(&*cpu, false);
        let reservation = if ctx.limited {
            match ctx.budget.reserve(slice) {
                Some(reservation) => Some(reservation),
                None => break,
            }
        } else {
            None
        };
        let slice_budget = reservation.as_ref().map_or(slice, Reservation::amount);
        let retired = match cpu.exec(slice_budget) {
            Ok(steps) => {
                if let Some(reservation) = reservation {
                    reservation.commit(steps);
                }
                // Work-driven virtual time. Aggregate adds every retired
                // instruction; div spreads each slice across the running harts
                // so the guest timer rate does not scale with the hart count.
                if steps > 0 {
                    match hub.clock_mode {
                        MttcgClock::Aggregate => platform.tick(steps),
                        MttcgClock::Div => platform.tick_div(steps, hub.active_harts()),
                    }
                }
                steps
            }
            Err(err) => {
                drop(reservation);
                let msg = format!("hart {hart} execution error: {err}");
                record_failure(failure, failed, stop, hub, &msg);
                break;
            }
        };
        let waiting = cpu.is_waiting_for_interrupt();
        if waiting {
            hub.set_hart_active(hart, false);
        }
        if retired == 0 && !waiting && !cpu.is_halted() {
            // The hart yielded no instruction (for example an ARM secondary
            // still in its spin-table poll). Its slice budget was refunded
            // above; park on the normal wake cadence instead of hot-spinning
            // while holding the remaining budget from runnable siblings.
            let generation = hub.generation();
            hub.set_hart_active(hart, false);
            status.publish(&*cpu, true);
            match hub.park(hart, u64::MAX, generation) {
                ParkResult::Stop | ParkResult::Failed => break,
                ParkResult::Woke => {}
            }
            if stop.load(Ordering::Acquire) || failed.load(Ordering::Acquire) {
                break;
            }
            continue;
        }
        status.publish(&*cpu, waiting);
        if platform.mtime() >= hub.min_deadline() {
            hub.notify();
        }
    }
    hub.set_hart_active(hart, false);
    status.publish(&*cpu, cpu.is_waiting_for_interrupt());
    // Wake the supervisor immediately when this worker stops (budget
    // exhausted, halt, stop/error) so the quantum boundary does not wait for
    // the safety-poll timeout.
    hub.notify();
    cpu
}

/// Boot-time inputs for one MTTCG slice run.
pub struct MttcgBootSpec<'a> {
    pub stop: Arc<AtomicBool>,
    pub max_steps: u64,
    pub interactive: bool,
    pub config: &'a MttcgConfig,
    pub mode: MttcgMode,
    pub tuning: &'a MttcgTuning,
    pub console_out: &'a mut Option<Box<dyn IoWrite + Send>>,
    pub all_output: &'a mut Vec<u8>,
    pub poll_io: Option<&'a (dyn Fn() + Send + Sync)>,
    pub device_poll: Option<&'a (dyn Fn() + Send + Sync)>,
    pub device_next_event: Option<&'a (dyn Fn() -> Option<u64> + Send + Sync)>,
    pub timeline: Option<TimelineHandle>,
    pub fence_epoch: Arc<AtomicU64>,
}

/// Run free-running harts until the guest stops, the step budget expires or a
/// platform hook requests a stop. Returns the harts even when the run fails so
/// the caller can restore or inspect their final state.
pub fn run_mttcg_boot(
    mut cpus: Vec<Box<dyn MttcgHart>>,
    platform: Arc<dyn MttcgPlatform>,
    spec: MttcgBootSpec<'_>,
) -> (Vec<Box<dyn MttcgHart>>, Result<MttcgStats, String>) {
    let MttcgBootSpec {
        stop,
        max_steps,
        interactive,
        config,
        mode,
        tuning,
        console_out,
        all_output,
        poll_io,
        device_poll,
        device_next_event,
        timeline,
        fence_epoch,
    } = spec;
    let num_harts = platform.num_harts();
    if num_harts == 0 || cpus.len() != num_harts {
        return (
            cpus,
            Err("MTTCG requires at least one hart matching the platform".to_string()),
        );
    }

    let clock = platform.shared_clock();
    let clock_mode = config.clock;
    let failed = Arc::new(AtomicBool::new(false));
    let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    // Internal worker stop flag: the caller's `stop` is an input only (the
    // guest finisher, console or a hook may set it). Returning from a sliced
    // engine call must not latch the external stop flag, or a resumed slice
    // would terminate immediately.
    let call_stop = Arc::new(AtomicBool::new(false));
    let initial_active: Vec<bool> = cpus
        .iter()
        .map(|cpu| !cpu.is_halted() && !cpu.is_waiting_for_interrupt())
        .collect();
    let hub = Arc::new(WakeHub::new(
        num_harts,
        initial_active,
        clock.clone(),
        clock_mode,
        call_stop.clone(),
        failed.clone(),
    ));
    let statuses: Vec<Arc<HartStatus>> = (0..num_harts)
        .map(|_| Arc::new(HartStatus::new()))
        .collect();

    // Free-running harts execute on worker threads while the supervisor
    // polls timers/console/devices. A single-hart scope whose platform
    // declares exclusive ownership of its direct backing (no host-poll DMA
    // hook or concurrent scope) keeps its fast-TLB handle; multi-hart and
    // shared-monitor scopes always drop it and use the synchronized MemBus.
    let keep_direct = num_harts == 1 && !config.enabled && platform.direct_memory_allowed();
    if !keep_direct {
        for cpu in cpus.iter_mut() {
            cpu.disable_direct_memory();
        }
    }

    if config.enabled {
        // Share one atomic monitor across the scope: AMO/LR/SC serialization
        // and reservation epochs must span harts. The first provider's handle
        // is distributed to every hart before any hart is enabled.
        let shared_monitor = cpus.iter().find_map(|cpu| cpu.atomic_monitor_handle());
        if let Some(monitor) = shared_monitor {
            for cpu in cpus.iter_mut() {
                cpu.set_atomic_monitor(Some(Arc::clone(&monitor)));
            }
        }
        for cpu in cpus.iter_mut() {
            cpu.enable_mttcg(clock.clone(), fence_epoch.clone());
        }
    }

    platform.set_smp_claim(true);
    let hook: WakeHook = {
        let hub = hub.clone();
        Arc::new(move || hub.notify())
    };
    platform.set_wake_hook(Some(hook));
    platform.enter_scope_slice();
    struct SliceScopeGuard<'a>(&'a dyn MttcgPlatform);
    impl Drop for SliceScopeGuard<'_> {
        fn drop(&mut self) {
            self.0.leave_scope_slice();
        }
    }
    let _scope_guard = SliceScopeGuard(platform.as_ref());

    debug!(
        target: "boot",
        "MTTCG slice: {} harts, mode={}, clock={}, slice={} instructions",
        num_harts,
        mode.as_str(),
        clock_mode.as_str(),
        config.slice
    );
    let start_ns = tuning.ticks_to_ns(clock.load(Ordering::Acquire));
    record_mttcg_observed(
        &timeline,
        start_ns,
        "mttcg.start",
        format!(
            "harts={} mode={} clock={} slice={}",
            num_harts,
            mode.as_str(),
            clock_mode.as_str(),
            config.slice
        ),
    );

    let initial_steps: u64 = cpus
        .iter()
        .map(|cpu| cpu.insn_count())
        .fold(0u64, u64::saturating_add);
    let budget = Arc::new(SliceBudget::new(if max_steps == 0 {
        u64::MAX
    } else {
        max_steps.saturating_sub(initial_steps)
    }));
    let limited = max_steps != 0;
    let mut handles = Vec::with_capacity(num_harts);
    for (hart, cpu) in cpus.into_iter().enumerate() {
        let platform = platform.clone();
        let status = statuses[hart].clone();
        let hub = hub.clone();
        let stop = call_stop.clone();
        let failed = failed.clone();
        let failure = failure.clone();
        let slice = config.slice;
        let idle_horizon = tuning.idle_horizon_ticks;
        let budget = Arc::clone(&budget);
        handles.push(std::thread::spawn(move || {
            let worker = WorkerContext {
                slice,
                platform: platform.as_ref(),
                hub: &hub,
                idle_horizon,
                stop: &stop,
                failed: &failed,
                failure: &failure,
                budget,
                limited,
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                worker_loop(cpu, hart, &status, &worker)
            }));
            match result {
                Ok(cpu) => (Some(cpu), None),
                Err(payload) => {
                    let msg = panic_message(payload);
                    record_failure(&failure, &failed, &stop, &hub, &msg);
                    (None, Some(msg))
                }
            }
        }));
    }

    let mut idle_ticks = 0u64;
    let mut slice_idle_ticks = 0u64;
    let mut slice_pause = false;
    let mut next_progress = 10_000_000u64;
    let mut last_kick = Instant::now();
    // Return from idle after one interactive slice of virtual time even in
    // batch mode so concurrent free-running scopes stay roughly in step and
    // scheduler hooks observe input/device deadlines at a fine granularity.
    let idle_slice_cap = tuning.idle_slice_ticks.max(1);
    let mut loop_result: Result<(), String> = (|| {
        loop {
            if stop.load(Ordering::Acquire)
                || failed.load(Ordering::Acquire)
                || call_stop.load(Ordering::Acquire)
            {
                break;
            }
            // Host-side device queues (virtio-net RX) are polled here because
            // the free-running harts have no CPU exits to hook.
            if let Some(poll) = poll_io {
                poll();
            }
            if let Some(poll) = device_poll {
                poll();
            }
            let steps: u64 = statuses
                .iter()
                .map(|status| status.steps.load(Ordering::Relaxed))
                .sum();
            if max_steps != 0 && steps >= max_steps {
                break;
            }
            if limited && budget.exhausted() {
                // All reserved instructions have been committed; the worker
                // status publishes may lag by one exec chunk, so continue the
                // next slice rather than treating the engine as finished.
                slice_pause = true;
                break;
            }
            if steps >= next_progress {
                debug!(target: "boot", steps, harts = num_harts, "mttcg progress");
                for (hart, status) in statuses.iter().enumerate() {
                    debug!(target: "boot", hart,
                        pc = format_args!("0x{:X}", status.pc.load(Ordering::Relaxed)),
                        state = status.state.load(Ordering::Relaxed),
                        steps = status.steps.load(Ordering::Relaxed),
                        "mttcg hart");
                }
                while next_progress <= steps {
                    next_progress += 10_000_000;
                }
            }

            if !interactive {
                let out = platform.take_uart_output();
                if !out.is_empty() {
                    if let Some(writer) = console_out.as_mut() {
                        writer
                            .write_all(&out)
                            .map_err(|e| format!("failed to write UART output: {e}"))?;
                        let _ = writer.flush();
                    }
                    all_output.extend_from_slice(&out);
                }
                if tuning.early_stop_on_init
                    && !tuning.init_marker.is_empty()
                    && all_output
                        .windows(tuning.init_marker.len())
                        .any(|window| window == tuning.init_marker)
                {
                    info!(target: "boot", "initramfs /init reached; stopping early");
                    break;
                }
            }
            if statuses
                .iter()
                .all(|status| status.state.load(Ordering::Acquire) == HART_HALTED)
            {
                break;
            }

            let (all_parked, hub_deadline) = hub.snapshot(&statuses);
            platform.set_all_harts_parked(all_parked);
            let device_deadline = device_next_event
                .and_then(|next| next())
                .unwrap_or(u64::MAX);
            let min_deadline = hub_deadline.min(device_deadline);
            let idle_advance_allowed = platform.idle_advance_allowed();
            if all_parked {
                if min_deadline == u64::MAX {
                    if interactive {
                        if !idle_advance_allowed {
                            slice_pause = true;
                            break;
                        }
                        let advance = tuning.idle_slice_ticks;
                        tuning.sleep_ticks(advance);
                        if hub.idle_advance(advance, &statuses, platform.as_ref()) {
                            idle_ticks += advance;
                            let now = clock.load(Ordering::Acquire);
                            record_mttcg_observed(
                                &timeline,
                                tuning.ticks_to_ns(now),
                                "mttcg.idle_advance",
                                format!("advance_ticks={advance} clock={now}"),
                            );
                        }
                        if let Some(poll) = device_poll {
                            poll();
                        }
                        slice_idle_ticks = slice_idle_ticks.saturating_add(advance);
                        if slice_idle_ticks >= idle_slice_cap {
                            slice_pause = true;
                            break;
                        }
                    } else {
                        // Every live hart is parked with only an asynchronous
                        // external wake source (no timeout arm). Return the
                        // slice instead of resuming WFI as a NOP busy loop;
                        // scheduler hooks / device wake hints service it.
                        slice_pause = true;
                        break;
                    }
                } else {
                    let now = clock.load(Ordering::Acquire);
                    if device_deadline <= now {
                        // A device or platform hook deadline is due; return to
                        // the scheduler so its hooks can service it.
                        slice_pause = true;
                        break;
                    }
                    if min_deadline <= now {
                        hub.notify();
                        std::thread::sleep(Duration::from_micros(200));
                    } else if !idle_advance_allowed {
                        // Shared-device platform hooks coordinate idle time
                        // across scopes; return so they can advance the shared
                        // timer only when every scope is parked.
                        slice_pause = true;
                        break;
                    } else {
                        let cap = if interactive {
                            tuning.idle_slice_ticks
                        } else {
                            tuning.idle_batch_jump
                        };
                        let advance = (min_deadline - now).min(cap);
                        if interactive {
                            tuning.sleep_ticks(advance);
                        }
                        if hub.idle_advance(advance, &statuses, platform.as_ref()) {
                            idle_ticks += advance;
                            let now = clock.load(Ordering::Acquire);
                            record_mttcg_observed(
                                &timeline,
                                tuning.ticks_to_ns(now),
                                "mttcg.idle_advance",
                                format!("advance_ticks={advance} clock={now}"),
                            );
                        }
                        if let Some(poll) = device_poll {
                            poll();
                        }
                        slice_idle_ticks = slice_idle_ticks.saturating_add(advance);
                        if slice_idle_ticks >= idle_slice_cap {
                            slice_pause = true;
                            break;
                        }
                    }
                }
            } else {
                // Running harts drive the clock. Wake parked harts
                // periodically so external PLIC/UART interrupts are polled
                // even if a device hook was missed.
                if last_kick.elapsed() >= Duration::from_millis(1) {
                    hub.notify();
                    last_kick = Instant::now();
                }
                hub.wait_timeout(Duration::from_micros(200));
            }
        }
        Ok(())
    })();

    call_stop.store(true, Ordering::Release);
    hub.notify();

    let mut restored = Vec::with_capacity(num_harts);
    let mut worker_error: Option<String> = None;
    for handle in handles {
        match handle.join() {
            Ok((Some(cpu), _)) => restored.push(cpu),
            Ok((None, msg)) => {
                if worker_error.is_none() {
                    worker_error = msg;
                }
            }
            Err(_) => {
                if worker_error.is_none() {
                    worker_error = Some("hart thread panicked".to_string());
                }
            }
        }
    }

    platform.set_wake_hook(None);
    platform.set_smp_claim(false);

    // Flush any bytes a hart emitted immediately before halting or before the
    // slice budget ended; the loop may exit before its next drain pass.
    if !interactive {
        let out = platform.take_uart_output();
        if !out.is_empty() {
            if let Some(writer) = console_out.as_mut() {
                if let Err(error) = writer
                    .write_all(&out)
                    .and_then(|()| writer.flush())
                    .map_err(|e| format!("failed to write UART output: {e}"))
                {
                    if loop_result.is_ok() {
                        loop_result = Err(error);
                    }
                }
            }
            all_output.extend_from_slice(&out);
        }
    }

    if let Err(error) = &loop_result {
        let now = clock.load(Ordering::Acquire);
        record_mttcg_observed(
            &timeline,
            tuning.ticks_to_ns(now),
            "mttcg.error",
            format!("error={error} clock={now}"),
        );
    }

    let worker_result = match worker_error {
        Some(msg) => Err(msg),
        None => Ok(()),
    };
    let shared_result = match failure.lock_or_recover().clone() {
        Some(msg) => Err(msg),
        None => Ok(()),
    };
    let result = loop_result.and(worker_result).and(shared_result);

    let stats = if result.is_ok() {
        let steps = statuses
            .iter()
            .map(|status| status.steps.load(Ordering::Relaxed))
            .sum();
        let final_clock = clock.load(Ordering::Acquire);
        let overrun = budget.overrun();
        if overrun > 0 {
            warn!(
                target: "boot",
                "MTTCG slice overran its instruction budget by {overrun} instructions"
            );
        }
        record_mttcg_observed(
            &timeline,
            tuning.ticks_to_ns(final_clock),
            "mttcg.stop",
            format!("steps={steps} idle_ticks={idle_ticks} overrun={overrun} clock={final_clock}"),
        );
        Ok(MttcgStats {
            steps,
            idle_ticks,
            paused: slice_pause,
            overrun,
        })
    } else {
        Err(result.err().unwrap_or_default())
    };
    (restored, stats)
}

fn record_mttcg_observed(
    timeline: &Option<TimelineHandle>,
    local_time_ns: u64,
    kind: &str,
    detail: String,
) {
    if let Some(timeline) = timeline {
        let mut timeline = timeline.lock_or_recover();
        // MTTCG harts share the scheduler's timeline but advance their own
        // instruction-driven clock. Stamp the global timeline axis at the
        // current monotonic mark and keep the local clock in the domain
        // sample so slice boundaries cannot move the global timeline
        // backwards or perturb the canonical digest.
        let global_time_ns = timeline.last_time_ns();
        if timeline
            .record_observed_domain_sample(
                global_time_ns,
                ClockDomain::Mttcg,
                local_time_ns,
                kind,
                detail.clone(),
            )
            .is_err()
        {
            timeline.record_observed(global_time_ns, ClockDomain::Mttcg, kind, detail);
        }
    }
}
