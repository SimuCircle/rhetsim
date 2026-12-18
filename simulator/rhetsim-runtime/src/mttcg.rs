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
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Instructions a hart executes between scheduling bookkeeping updates.
pub const DEFAULT_SLICE: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MttcgMode {
    /// All guest accesses go through the locked MemBus/Dram path.
    Safe,
    /// QEMU-style direct-DRAM fast path with host atomics/fences (x86-64).
    Fast,
}

impl MttcgMode {
    pub fn as_str(self) -> &'static str {
        match self {
            MttcgMode::Safe => "safe",
            MttcgMode::Fast => "fast",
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
    /// Fast mode needs the JIT (the direct-DRAM fast path lives in generated
    /// code) and is validated on x86-64 only.
    pub fn effective_mode(&self, jit_enabled: bool) -> MttcgMode {
        match self.mode {
            Some(mode) => mode,
            None if cfg!(target_arch = "x86_64") && jit_enabled => MttcgMode::Fast,
            None => MttcgMode::Safe,
        }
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
    fn ticks_to_ns(&self, ticks: u64) -> u64 {
        let hz = self.timebase_hz.max(1);
        ticks.saturating_mul(1_000_000_000 / hz)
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
    force_resume: Vec<bool>,
    min_deadline: u64,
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
    ForceResume,
}

/// Park/unpark rendezvous between the hart workers and the idle manager.
///
/// The hub mutex never nests a device lock: workers compute their deadlines
/// before calling `park`, and the idle manager only reads atomics while
/// holding it.
struct WakeHub {
    clock: Arc<AtomicU64>,
    clock_mode: MttcgClock,
    active_harts: AtomicU32,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    state: Mutex<HubState>,
    cv: Condvar,
}

impl WakeHub {
    fn new(
        num_harts: usize,
        clock: Arc<AtomicU64>,
        clock_mode: MttcgClock,
        stop: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
    ) -> Self {
        Self {
            clock,
            clock_mode,
            active_harts: AtomicU32::new(1),
            stop,
            failed,
            state: Mutex::new(HubState {
                parked: vec![false; num_harts],
                deadlines: vec![u64::MAX; num_harts],
                force_resume: vec![false; num_harts],
                min_deadline: u64::MAX,
            }),
            cv: Condvar::new(),
        }
    }

    fn set_active_harts(&self, active: usize) {
        self.active_harts
            .store(active.max(1) as u32, Ordering::Relaxed);
    }

    fn active_harts(&self) -> u64 {
        u64::from(self.active_harts.load(Ordering::Relaxed).max(1))
    }

    fn notify(&self) {
        // Hold the mutex while notifying; waiters use the same mutex for their
        // predicate check, which rules out a lost wakeup.
        let _state = self.state.lock_or_recover();
        self.cv.notify_all();
    }

    fn min_deadline(&self) -> u64 {
        let state = self.state.lock_or_recover();
        state.min_deadline
    }

    /// (all non-halted harts parked, earliest parked deadline)
    fn snapshot(&self, statuses: &[Arc<HartStatus>]) -> (bool, u64) {
        let state = self.state.lock_or_recover();
        (all_parked_locked(&state, statuses), state.min_deadline)
    }

    /// Advance the shared clock only if every non-halted hart is still parked.
    /// The check and the increment happen under the hub lock, so a hart cannot
    /// unpark and start running between them.
    fn idle_advance(&self, advance: u64, statuses: &[Arc<HartStatus>]) -> bool {
        let state = self.state.lock_or_recover();
        if !all_parked_locked(&state, statuses) {
            return false;
        }
        self.clock.fetch_add(advance, Ordering::Release);
        self.cv.notify_all();
        true
    }

    fn park(&self, hart: usize, deadline: u64) -> ParkResult {
        let mut state = self.state.lock_or_recover();
        state.parked[hart] = true;
        state.deadlines[hart] = deadline;
        state.recompute_min();
        let result = if self.stop.load(Ordering::Acquire) {
            ParkResult::Stop
        } else if self.failed.load(Ordering::Acquire) {
            ParkResult::Failed
        } else if state.force_resume[hart] {
            state.force_resume[hart] = false;
            ParkResult::ForceResume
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

    fn force_resume_all(&self) {
        let mut state = self.state.lock_or_recover();
        for hart in 0..state.parked.len() {
            if state.parked[hart] {
                state.force_resume[hart] = true;
            }
        }
        self.cv.notify_all();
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

#[allow(clippy::too_many_arguments)]
fn worker_loop<P: MttcgPlatform + ?Sized>(
    mut cpu: Box<dyn MttcgHart>,
    hart: usize,
    slice: u64,
    platform: &P,
    status: &HartStatus,
    hub: &WakeHub,
    idle_horizon: u64,
    stop: &AtomicBool,
    failed: &AtomicBool,
    failure: &Mutex<Option<String>>,
) -> Box<dyn MttcgHart> {
    status.publish(&*cpu, false);
    loop {
        if stop.load(Ordering::Acquire) || failed.load(Ordering::Acquire) {
            break;
        }
        if cpu.is_halted() {
            break;
        }
        if cpu.is_waiting_for_interrupt() {
            let deadline = cpu.wake_deadline(idle_horizon);
            if deadline == u64::MAX {
                // No enabled wake source: WFI is architecturally a NOP, so
                // resume and keep executing (a device IRQ may arrive later).
                cpu.resume_from_wfi();
            } else {
                status.publish(&*cpu, true);
                match hub.park(hart, deadline) {
                    ParkResult::Stop | ParkResult::Failed => break,
                    ParkResult::ForceResume => cpu.resume_from_wfi(),
                    ParkResult::Woke => {
                        cpu.sync_interrupts();
                        let _ = cpu.wake_from_wfi();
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

        status.publish(&*cpu, false);
        match cpu.exec(slice) {
            Ok(steps) => {
                // Work-driven virtual time. Aggregate adds every retired
                // instruction; div spreads each slice across the running harts
                // so the guest timer rate does not scale with the hart count.
                if steps > 0 {
                    match hub.clock_mode {
                        MttcgClock::Aggregate => platform.tick(steps),
                        MttcgClock::Div => platform.tick(steps / hub.active_harts()),
                    }
                }
            }
            Err(err) => {
                let msg = format!("hart {hart} execution error: {err}");
                record_failure(failure, failed, stop, hub, &msg);
                break;
            }
        }
        status.publish(&*cpu, cpu.is_waiting_for_interrupt());
        if platform.mtime() >= hub.min_deadline() {
            hub.notify();
        }
    }
    status.publish(&*cpu, cpu.is_waiting_for_interrupt());
    cpu
}

/// Run free-running harts until the guest stops, the step budget expires or a
/// platform hook requests a stop. Returns the harts even when the run fails so
/// the caller can restore or inspect their final state.
#[allow(clippy::too_many_arguments)]
pub fn run_mttcg_boot(
    mut cpus: Vec<Box<dyn MttcgHart>>,
    platform: Arc<dyn MttcgPlatform>,
    stop: Arc<AtomicBool>,
    max_steps: u64,
    interactive: bool,
    config: &MttcgConfig,
    mode: MttcgMode,
    tuning: &MttcgTuning,
    console_out: &mut Option<Box<dyn IoWrite + Send>>,
    all_output: &mut Vec<u8>,
    poll_io: Option<&(dyn Fn() + Send + Sync)>,
    device_poll: Option<&(dyn Fn() + Send + Sync)>,
    device_next_event: Option<&(dyn Fn() -> Option<u64> + Send + Sync)>,
    timeline: Option<TimelineHandle>,
    fence_epoch: Arc<AtomicU64>,
) -> (Vec<Box<dyn MttcgHart>>, Result<MttcgStats, String>) {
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
    let hub = Arc::new(WakeHub::new(
        num_harts,
        clock.clone(),
        clock_mode,
        call_stop.clone(),
        failed.clone(),
    ));
    let statuses: Vec<Arc<HartStatus>> = (0..num_harts)
        .map(|_| Arc::new(HartStatus::new()))
        .collect();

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

    debug!(
        target: "boot",
        "MTTCG slice: {} harts, mode={}, clock={}, slice={} instructions",
        num_harts,
        mode.as_str(),
        clock_mode.as_str(),
        config.slice
    );
    record_mttcg(
        &timeline,
        0,
        "mttcg.start",
        format!(
            "harts={} mode={} clock={} slice={}",
            num_harts,
            mode.as_str(),
            clock_mode.as_str(),
            config.slice
        ),
    );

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
        handles.push(std::thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                worker_loop(
                    cpu,
                    hart,
                    slice,
                    platform.as_ref(),
                    &status,
                    &hub,
                    idle_horizon,
                    &stop,
                    &failed,
                    &failure,
                )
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
    let mut no_source_rounds = 0u64;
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
            let active = statuses
                .iter()
                .filter(|status| status.state.load(Ordering::Acquire) == HART_RUNNING)
                .count();
            hub.set_active_harts(active);
            let steps: u64 = statuses
                .iter()
                .map(|status| status.steps.load(Ordering::Relaxed))
                .sum();
            if steps >= max_steps {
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
                        if hub.idle_advance(advance, &statuses) {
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
                    } else if !idle_advance_allowed {
                        slice_pause = true;
                        break;
                    } else {
                        hub.force_resume_all();
                        no_source_rounds += 1;
                        if no_source_rounds > tuning.idle_batch_rounds {
                            warn!(
                                target: "boot",
                                "all harts parked with no reachable timer; stopping"
                            );
                            break;
                        }
                        std::thread::sleep(Duration::from_micros(200));
                    }
                } else {
                    no_source_rounds = 0;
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
                        if hub.idle_advance(advance, &statuses) {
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
                no_source_rounds = 0;
                // Running harts drive the clock. Wake parked harts
                // periodically so external PLIC/UART interrupts are polled
                // even if a device hook was missed.
                if last_kick.elapsed() >= Duration::from_millis(1) {
                    hub.notify();
                    last_kick = Instant::now();
                }
                std::thread::sleep(Duration::from_micros(200));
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
        record_mttcg_observed(
            &timeline,
            tuning.ticks_to_ns(final_clock),
            "mttcg.stop",
            format!("steps={steps} idle_ticks={idle_ticks} clock={final_clock}"),
        );
        Ok(MttcgStats {
            steps,
            idle_ticks,
            paused: slice_pause,
        })
    } else {
        Err(result.err().unwrap_or_default())
    };
    (restored, stats)
}

fn record_mttcg(timeline: &Option<TimelineHandle>, time_ns: u64, kind: &str, detail: String) {
    if let Some(timeline) = timeline {
        {
            let mut timeline = timeline.lock_or_recover();
            timeline.record(time_ns, ClockDomain::Mttcg, kind, detail);
        }
    }
}

fn record_mttcg_observed(
    timeline: &Option<TimelineHandle>,
    time_ns: u64,
    kind: &str,
    detail: String,
) {
    if let Some(timeline) = timeline {
        {
            let mut timeline = timeline.lock_or_recover();
            timeline.record_observed(time_ns, ClockDomain::Mttcg, kind, detail);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct HaltHart {
        pc: u64,
    }

    impl MttcgHart for HaltHart {
        fn exec(&mut self, _slice: u64) -> Result<u64, String> {
            Ok(0)
        }

        fn is_halted(&self) -> bool {
            true
        }

        fn is_waiting_for_interrupt(&self) -> bool {
            false
        }

        fn sync_interrupts(&mut self) {}

        fn wake_from_wfi(&mut self) -> bool {
            false
        }

        fn resume_from_wfi(&mut self) {}

        fn insn_count(&self) -> u64 {
            0
        }

        fn pc(&self) -> u64 {
            self.pc
        }

        fn wake_deadline(&self, _horizon: u64) -> u64 {
            u64::MAX
        }

        fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}

        fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
            self
        }
    }

    struct TestPlatform {
        num_harts: usize,
        clock: Arc<AtomicU64>,
        wake_hooks: AtomicUsize,
        smp_claim: AtomicBool,
    }

    impl TestPlatform {
        fn new() -> Self {
            Self::with_harts(2)
        }

        fn with_harts(num_harts: usize) -> Self {
            Self {
                num_harts,
                clock: Arc::new(AtomicU64::new(0)),
                wake_hooks: AtomicUsize::new(0),
                smp_claim: AtomicBool::new(false),
            }
        }
    }

    impl MttcgPlatform for TestPlatform {
        fn num_harts(&self) -> usize {
            self.num_harts
        }

        fn shared_clock(&self) -> Arc<AtomicU64> {
            self.clock.clone()
        }

        fn mtime(&self) -> u64 {
            self.clock.load(Ordering::Relaxed)
        }

        fn tick(&self, steps: u64) {
            self.clock.fetch_add(steps, Ordering::Relaxed);
        }

        fn set_wake_hook(&self, _hook: Option<WakeHook>) {
            self.wake_hooks.fetch_add(1, Ordering::Relaxed);
        }

        fn set_smp_claim(&self, enabled: bool) {
            self.smp_claim.store(enabled, Ordering::Relaxed);
        }

        fn take_uart_output(&self) -> Vec<u8> {
            Vec::new()
        }
    }

    fn tuning() -> MttcgTuning {
        MttcgTuning {
            timebase_hz: 10_000_000,
            idle_slice_ticks: 100_000,
            idle_batch_jump: 10_000_000,
            idle_horizon_ticks: 36_000_000_000,
            idle_batch_rounds: 10_000,
            init_marker: b"INIT".to_vec(),
            early_stop_on_init: true,
        }
    }

    fn config() -> MttcgConfig {
        MttcgConfig {
            enabled: true,
            mode: Some(MttcgMode::Safe),
            clock: MttcgClock::Div,
            slice: 1,
        }
    }

    #[test]
    fn effective_mode_is_explicit_or_arch_default() {
        let explicit = MttcgConfig {
            mode: Some(MttcgMode::Safe),
            ..config()
        };
        assert_eq!(explicit.effective_mode(true), MttcgMode::Safe);
        let automatic = MttcgConfig {
            mode: None,
            ..config()
        };
        let expected = if cfg!(target_arch = "x86_64") {
            MttcgMode::Fast
        } else {
            MttcgMode::Safe
        };
        assert_eq!(automatic.effective_mode(true), expected);
        assert_eq!(automatic.effective_mode(false), MttcgMode::Safe);
    }

    #[test]
    fn run_restores_harts_and_clears_platform_hooks() {
        let platform = Arc::new(TestPlatform::new());
        let harts: Vec<Box<dyn MttcgHart>> = vec![
            Box::new(HaltHart { pc: 0x1000 }),
            Box::new(HaltHart { pc: 0x2000 }),
        ];
        let (restored, result) = run_mttcg_boot(
            harts,
            platform.clone(),
            Arc::new(AtomicBool::new(false)),
            1000,
            false,
            &config(),
            MttcgMode::Safe,
            &tuning(),
            &mut None,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            Arc::new(AtomicU64::new(0)),
        );
        assert_eq!(restored.len(), 2);
        let pcs: Vec<u64> = restored
            .into_iter()
            .map(|hart| hart.into_any().downcast::<HaltHart>().expect("HaltHart").pc)
            .collect();
        assert_eq!(pcs, vec![0x1000, 0x2000]);
        let stats = result.expect("stats");
        assert_eq!(stats.steps, 0);
        assert!(!platform.smp_claim.load(Ordering::Relaxed));
        assert_eq!(platform.wake_hooks.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn run_accepts_a_single_hart() {
        let platform = Arc::new(TestPlatform::with_harts(1));
        let harts: Vec<Box<dyn MttcgHart>> = vec![Box::new(HaltHart { pc: 0x1000 })];
        let (restored, result) = run_mttcg_boot(
            harts,
            platform,
            Arc::new(AtomicBool::new(false)),
            1000,
            false,
            &config(),
            MttcgMode::Safe,
            &tuning(),
            &mut None,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            Arc::new(AtomicU64::new(0)),
        );
        assert_eq!(restored.len(), 1);
        assert!(result.is_ok(), "{:?}", result.err());
    }

    /// A hart that records the fence epoch it is wired to and, on exec,
    /// bumps the shared epoch once per slice (like a FENCE.I publisher).
    struct EpochHart {
        epoch: Option<Arc<AtomicU64>>,
        bumped: bool,
    }

    impl MttcgHart for EpochHart {
        fn exec(&mut self, _slice: u64) -> Result<u64, String> {
            if !self.bumped {
                if let Some(epoch) = &self.epoch {
                    epoch.fetch_add(1, Ordering::AcqRel);
                }
                self.bumped = true;
            }
            Ok(1)
        }
        fn is_halted(&self) -> bool {
            self.bumped
        }
        fn is_waiting_for_interrupt(&self) -> bool {
            false
        }
        fn sync_interrupts(&mut self) {}
        fn wake_from_wfi(&mut self) -> bool {
            false
        }
        fn resume_from_wfi(&mut self) {}
        fn insn_count(&self) -> u64 {
            0
        }
        fn pc(&self) -> u64 {
            0
        }
        fn wake_deadline(&self, _horizon: u64) -> u64 {
            u64::MAX
        }
        fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, fence_epoch: Arc<AtomicU64>) {
            self.epoch = Some(fence_epoch);
        }
        fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
            self
        }
    }

    #[test]
    fn fence_epoch_survives_across_slices() {
        let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
        let epoch = Arc::new(AtomicU64::new(0));
        let harts = vec![Box::new(EpochHart {
            epoch: None,
            bumped: false,
        }) as Box<dyn MttcgHart>];
        // Slice 1: the hart is wired to the caller-owned epoch and bumps it.
        let (harts, result) = run_mttcg_boot(
            harts,
            Arc::clone(&platform),
            Arc::new(AtomicBool::new(false)),
            1,
            false,
            &config(),
            MttcgMode::Safe,
            &tuning(),
            &mut None,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            Arc::clone(&epoch),
        );
        result.expect("slice 1");
        assert_eq!(epoch.load(Ordering::Acquire), 1, "slice 1 bumps the epoch");
        // Slice 2: the same caller-owned epoch is handed back in; a rebuilt
        // engine must see the slice-1 value instead of a fresh zero.
        let (harts, result) = run_mttcg_boot(
            harts,
            Arc::clone(&platform),
            Arc::new(AtomicBool::new(false)),
            1,
            false,
            &config(),
            MttcgMode::Safe,
            &tuning(),
            &mut None,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            Arc::clone(&epoch),
        );
        result.expect("slice 2");
        assert_eq!(
            epoch.load(Ordering::Acquire),
            1,
            "epoch must stay at 1 across slices (hart already bumped)"
        );
        assert!(!harts.is_empty());
    }

    #[test]
    fn runtime_distributes_one_shared_monitor() {
        struct MonitorHart {
            monitor: Arc<AtomicU64>,
            received: Option<Arc<dyn std::any::Any + Send + Sync>>,
        }
        impl MttcgHart for MonitorHart {
            fn exec(&mut self, _slice: u64) -> Result<u64, String> {
                Ok(0)
            }
            fn is_halted(&self) -> bool {
                true
            }
            fn is_waiting_for_interrupt(&self) -> bool {
                false
            }
            fn sync_interrupts(&mut self) {}
            fn wake_from_wfi(&mut self) -> bool {
                false
            }
            fn resume_from_wfi(&mut self) {}
            fn insn_count(&self) -> u64 {
                0
            }
            fn pc(&self) -> u64 {
                0
            }
            fn wake_deadline(&self, _horizon: u64) -> u64 {
                u64::MAX
            }
            fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _epoch: Arc<AtomicU64>) {}
            fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
                self
            }
            fn atomic_monitor_handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
                Some(Arc::clone(&self.monitor) as Arc<dyn std::any::Any + Send + Sync>)
            }
            fn set_atomic_monitor(
                &mut self,
                monitor: Option<Arc<dyn std::any::Any + Send + Sync>>,
            ) {
                self.received = monitor;
            }
        }
        let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::new());
        let shared = Arc::new(AtomicU64::new(0));
        let harts: Vec<Box<dyn MttcgHart>> = (0..2)
            .map(|_| {
                Box::new(MonitorHart {
                    monitor: Arc::clone(&shared),
                    received: None,
                }) as Box<dyn MttcgHart>
            })
            .collect();
        let (harts, result) = run_mttcg_boot(
            harts,
            Arc::clone(&platform),
            Arc::new(AtomicBool::new(false)),
            1,
            false,
            &config(),
            MttcgMode::Safe,
            &tuning(),
            &mut None,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            Arc::new(AtomicU64::new(0)),
        );
        result.expect("run");
        for hart in harts {
            let monitor = hart
                .into_any()
                .downcast::<MonitorHart>()
                .expect("MonitorHart")
                .received
                .expect("hart did not receive the shared monitor");
            let received = monitor
                .downcast::<AtomicU64>()
                .expect("monitor type survives the round trip");
            assert!(
                Arc::ptr_eq(&received, &shared),
                "every hart must receive the same monitor instance"
            );
        }
    }

    #[test]
    fn run_rejects_zero_harts() {
        struct ZeroPlatform;
        impl MttcgPlatform for ZeroPlatform {
            fn num_harts(&self) -> usize {
                0
            }
            fn shared_clock(&self) -> Arc<AtomicU64> {
                Arc::new(AtomicU64::new(0))
            }
            fn mtime(&self) -> u64 {
                0
            }
            fn tick(&self, _steps: u64) {}
            fn set_wake_hook(&self, _hook: Option<WakeHook>) {}
            fn set_smp_claim(&self, _enabled: bool) {}
            fn take_uart_output(&self) -> Vec<u8> {
                Vec::new()
            }
        }
        let (_, result) = run_mttcg_boot(
            Vec::new(),
            Arc::new(ZeroPlatform),
            Arc::new(AtomicBool::new(false)),
            1000,
            false,
            &config(),
            MttcgMode::Safe,
            &tuning(),
            &mut None,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            Arc::new(AtomicU64::new(0)),
        );
        let Err(error) = result else {
            panic!("zero harts must fail");
        };
        assert!(error.contains("at least one hart"), "{error}");
    }
}
