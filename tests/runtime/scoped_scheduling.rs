//! F1.4 — scope-gated scheduler tests.

#[path = "../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::backend::timing::{TimingKind, TimingModel};
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::error::RhetResult;
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_kit::{
    DomainPath, ExecutionScope, ExecutionScopeKind, ExecutionScopeState, ScopeOrigin,
};
use rhetsim_runtime::scheduler::{Scheduler, ScopeRunState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use support::cpu::{arm_cpu_with_ram, cpu_with_ram};

struct CountingUnit {
    id: UnitId,
    calls: Arc<AtomicU64>,
    consumed: Arc<AtomicU64>,
}

impl ExecutionBackend for CountingUnit {
    fn exec(&mut self, budget_ns: u64) -> RhetResult<u64> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.consumed.fetch_add(budget_ns, Ordering::SeqCst);
        Ok(budget_ns)
    }

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn save_state(&self) -> RhetResult<Vec<u8>> {
        Ok(Vec::new())
    }

    fn load_state(&mut self, _data: &[u8]) -> RhetResult<()> {
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "counting"
    }
}

impl Unit for CountingUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "counting"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    CountingUnit {
        execution_backend: |this| {
            Some(this)
        },
    }
}

struct PeriodicModel {
    period: u64,
    next: u64,
    fired: Arc<Mutex<Vec<u64>>>,
}

impl TimingModel for PeriodicModel {
    fn next_event_ns(&self) -> Option<u64> {
        Some(self.next)
    }

    fn advance(&mut self, now_ns: u64) -> RhetResult<()> {
        while self.next <= now_ns {
            self.fired.lock().expect("fired").push(self.next);
            self.next = self.next.saturating_add(self.period);
        }
        Ok(())
    }

    fn timing_kind(&self) -> TimingKind {
        TimingKind::Loose
    }
}

struct TimedUnit {
    id: UnitId,
    model: PeriodicModel,
}

impl Unit for TimedUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "timed"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    TimedUnit {
        timing_model: |this| {
            Some(&mut this.model)
        },
    }
}

fn counting(
    id: &str,
    calls: Arc<AtomicU64>,
    consumed: Arc<AtomicU64>,
) -> Arc<Mutex<Box<dyn Unit>>> {
    Arc::new(Mutex::new(Box::new(CountingUnit {
        id: UnitId::new(id),
        calls,
        consumed,
    })))
}

fn timed(id: &str, period: u64, fired: Arc<Mutex<Vec<u64>>>) -> Arc<Mutex<Box<dyn Unit>>> {
    Arc::new(Mutex::new(Box::new(TimedUnit {
        id: UnitId::new(id),
        model: PeriodicModel {
            period,
            next: period,
            fired,
        },
    })))
}

#[test]
fn multiple_sync_buses_advance_together() {
    let fired_a = Arc::new(Mutex::new(Vec::new()));
    let fired_b = Arc::new(Mutex::new(Vec::new()));
    let mut bus_a = SyncBus::new("a", 5);
    bus_a.add_participant(UnitId::new("a"));
    let mut bus_b = SyncBus::new("b", 5);
    bus_b.add_participant(UnitId::new("b"));

    let mut scheduler = Scheduler::new(5);
    scheduler.add_unit_in_scope(0, timed("a", 10, Arc::clone(&fired_a)));
    scheduler.add_unit_in_scope(0, timed("b", 25, Arc::clone(&fired_b)));
    scheduler.attach_sync_bus_in_scope(0, bus_a);
    scheduler.attach_sync_bus_in_scope(0, bus_b);

    let stats = scheduler.run(30, 5).expect("run");
    assert_eq!(stats.total_ns_elapsed, 30);
    assert_eq!(*fired_a.lock().expect("a"), vec![10, 20, 30]);
    assert_eq!(*fired_b.lock().expect("b"), vec![25]);
    assert_eq!(scheduler.sync_buses().count(), 2);
    for bus in scheduler.sync_buses() {
        assert_eq!(bus.current_time_ns(), 30);
    }
}

#[test]
fn created_scope_does_not_execute_until_started() {
    let calls = Arc::new(AtomicU64::new(0));
    let consumed = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(1);
    scheduler.add_unit_in_scope(
        1,
        counting("cpu0", Arc::clone(&calls), Arc::clone(&consumed)),
    );

    let stats = scheduler.run(100, 10).expect("idle run");
    assert_eq!(stats.total_ns_elapsed, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(scheduler.now_ns(), 0);

    scheduler.start_scope(1).expect("start");
    scheduler.run(100, 10).expect("running run");
    assert_eq!(calls.load(Ordering::SeqCst), 10);
    assert_eq!(consumed.load(Ordering::SeqCst), 100);
}

#[test]
fn paused_scope_is_skipped_while_others_run() {
    let calls0 = Arc::new(AtomicU64::new(0));
    let calls1 = Arc::new(AtomicU64::new(0));
    let consumed0 = Arc::new(AtomicU64::new(0));
    let consumed1 = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.add_scope(1);
    scheduler.add_unit_in_scope(
        0,
        counting("cpu0", Arc::clone(&calls0), Arc::clone(&consumed0)),
    );
    scheduler.add_unit_in_scope(
        1,
        counting("cpu1", Arc::clone(&calls1), Arc::clone(&consumed1)),
    );
    scheduler.start_scope(0).expect("start 0");
    scheduler.start_scope(1).expect("start 1");
    scheduler.pause_scope(1).expect("pause 1");

    scheduler.run(100, 10).expect("run");
    assert_eq!(calls0.load(Ordering::SeqCst), 10);
    assert_eq!(calls1.load(Ordering::SeqCst), 0);
    assert_eq!(scheduler.now_ns(), 100);
}

#[test]
fn paused_scope_bus_remains_clocked() {
    let fired = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicU64::new(0));
    let consumed = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(5);
    scheduler.add_scope(0);
    scheduler.add_scope(1);
    scheduler.add_unit_in_scope(0, counting("cpu0", calls, consumed));
    scheduler.add_unit_in_scope(1, timed("gpu0", 10, Arc::clone(&fired)));
    scheduler.start_scope(0).expect("start 0");
    scheduler.start_scope(1).expect("start 1");
    scheduler.pause_scope(1).expect("pause 1");

    scheduler.run(30, 5).expect("run");
    assert!(!fired.lock().expect("fired").is_empty());
}

#[test]
fn all_scopes_paused_run_does_not_advance_time() {
    let calls = Arc::new(AtomicU64::new(0));
    let consumed = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.add_unit_in_scope(0, counting("cpu0", calls, consumed));
    scheduler.start_scope(0).expect("start");
    scheduler.pause_scope(0).expect("pause");

    let stats = scheduler.run(100, 10).expect("paused run");
    assert_eq!(stats.total_ns_elapsed, 0);
    assert_eq!(scheduler.now_ns(), 0);
}

#[test]
fn stopped_scope_never_executes_again() {
    let calls = Arc::new(AtomicU64::new(0));
    let consumed = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.add_unit_in_scope(
        0,
        counting("cpu0", Arc::clone(&calls), Arc::clone(&consumed)),
    );
    scheduler.start_scope(0).expect("start");
    scheduler.run(20, 10).expect("first run");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    scheduler.stop_scope(0).expect("stop");
    scheduler.run(100, 10).expect("stopped run");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(scheduler.now_ns(), 20);
}

#[test]
fn quantum_accounting_with_two_scopes() {
    let calls0 = Arc::new(AtomicU64::new(0));
    let calls1 = Arc::new(AtomicU64::new(0));
    let consumed0 = Arc::new(AtomicU64::new(0));
    let consumed1 = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.add_scope(1);
    scheduler.add_unit_in_scope(
        0,
        counting("cpu0", Arc::clone(&calls0), Arc::clone(&consumed0)),
    );
    scheduler.add_unit_in_scope(
        1,
        counting("cpu1", Arc::clone(&calls1), Arc::clone(&consumed1)),
    );
    scheduler.start_scope(0).expect("start 0");
    scheduler.start_scope(1).expect("start 1");

    let stats = scheduler.run(100, 10).expect("run");
    assert_eq!(stats.total_ns_elapsed, 200);
    assert_eq!(calls0.load(Ordering::SeqCst), 10);
    assert_eq!(calls1.load(Ordering::SeqCst), 10);

    scheduler.pause_scope(1).expect("pause");
    let stats = scheduler.run(100, 10).expect("run 2");
    assert_eq!(stats.total_ns_elapsed, 100);
    assert_eq!(calls0.load(Ordering::SeqCst), 20);
    assert_eq!(calls1.load(Ordering::SeqCst), 10);
}

#[test]
fn scope_transitions_are_enforced() {
    let mut scheduler = Scheduler::new(1);
    scheduler.add_scope(3);
    assert_eq!(scheduler.scope_state(3), Some(ScopeRunState::Created));
    assert!(scheduler.pause_scope(3).is_err());
    scheduler.start_scope(3).expect("start");
    assert!(scheduler.start_scope(3).is_err());
    scheduler.pause_scope(3).expect("pause");
    scheduler.resume_scope(3).expect("resume");
    scheduler.stop_scope(3).expect("stop");
    assert!(scheduler.resume_scope(3).is_err());
}

#[test]
fn shared_execution_scope_is_the_single_lifecycle_authority() {
    let calls = Arc::new(AtomicU64::new(0));
    let consumed = Arc::new(AtomicU64::new(0));
    let scope = ExecutionScope::new(
        7,
        ExecutionScopeKind::Deterministic,
        ScopeOrigin::Domain(DomainPath::root()),
    );
    let handle = scope.clone();
    let mut scheduler = Scheduler::new(10);
    scheduler.add_execution_scope(handle);
    scheduler.add_unit_in_scope(
        7,
        counting("cpu0", Arc::clone(&calls), Arc::clone(&consumed)),
    );

    scheduler.start_scope(7).expect("start");
    assert_eq!(scope.state(), ExecutionScopeState::Running);
    scheduler.pause_scope(7).expect("pause");
    assert_eq!(scope.state(), ExecutionScopeState::Paused);
    scheduler.run(50, 10).expect("paused run");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Mutating the shared handle directly is visible to the scheduler.
    scope.clone().resume().expect("resume through clone");
    scheduler.run(20, 10).expect("resumed run");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(scheduler.now_ns(), 20);

    scheduler.stop_scope(7).expect("stop");
    assert_eq!(scope.state(), ExecutionScopeState::Stopped);
}

#[test]
fn deterministic_cpu_backends_support_noop_pause() {
    use rhetsim_kit::backend::execution::ExecutionBackend as Backend;

    let mut riscv = cpu_with_ram("cpu0", 4096, 0x8000_0000);
    assert!(Backend::supports_pause(&riscv));
    Backend::pause(&mut riscv).expect("riscv pause");
    Backend::resume(&mut riscv).expect("riscv resume");

    let mut arm = arm_cpu_with_ram("cpu0", 4096, 0);
    assert!(Backend::supports_pause(&arm));
    Backend::pause(&mut arm).expect("arm pause");
    Backend::resume(&mut arm).expect("arm resume");
}

struct SchedHart {
    clock: Arc<AtomicU64>,
    waiting: bool,
    pending: bool,
    deadline: u64,
    remaining: u64,
    executed: u64,
    halted: bool,
}

impl SchedHart {
    fn new(clock: Arc<AtomicU64>, remaining: u64, waiting: bool, deadline: u64) -> Self {
        Self {
            clock,
            waiting,
            pending: false,
            deadline,
            remaining,
            executed: 0,
            halted: remaining == 0,
        }
    }
}

impl rhetsim_core::backend::mttcg::MttcgHart for SchedHart {
    fn exec(&mut self, slice: u64) -> Result<u64, String> {
        if self.halted {
            return Ok(0);
        }
        let steps = slice.min(self.remaining);
        self.remaining -= steps;
        self.executed += steps;
        if self.remaining == 0 {
            self.halted = true;
            self.waiting = false;
        }
        Ok(steps)
    }

    fn is_halted(&self) -> bool {
        self.halted
    }

    fn is_waiting_for_interrupt(&self) -> bool {
        self.waiting
    }

    fn sync_interrupts(&mut self) {
        if self.waiting && self.clock.load(Ordering::Acquire) >= self.deadline {
            self.pending = true;
        }
    }

    fn wake_from_wfi(&mut self) -> bool {
        if self.waiting && self.pending {
            self.waiting = false;
            self.pending = false;
            true
        } else {
            false
        }
    }

    fn resume_from_wfi(&mut self) {
        self.waiting = false;
    }

    fn insn_count(&self) -> u64 {
        self.executed
    }

    fn pc(&self) -> u64 {
        0
    }

    fn wake_deadline(&self, _horizon: u64) -> u64 {
        if self.waiting {
            self.deadline
        } else {
            u64::MAX
        }
    }

    fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

struct SchedPlatform {
    clock: Arc<AtomicU64>,
    idle_advance: bool,
}

impl rhetsim_core::backend::mttcg::MttcgPlatform for SchedPlatform {
    fn num_harts(&self) -> usize {
        1
    }

    fn shared_clock(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.clock)
    }

    fn mtime(&self) -> u64 {
        self.clock.load(Ordering::Acquire)
    }

    fn tick(&self, steps: u64) {
        self.clock.fetch_add(steps, Ordering::AcqRel);
    }

    fn set_wake_hook(&self, _hook: Option<rhetsim_core::wake::WakeHook>) {}

    fn set_smp_claim(&self, _enabled: bool) {}

    fn take_uart_output(&self) -> Vec<u8> {
        Vec::new()
    }

    fn idle_advance_allowed(&self) -> bool {
        self.idle_advance
    }
}

fn scheduler_tuning() -> rhetsim_runtime::mttcg::MttcgTuning {
    rhetsim_runtime::mttcg::MttcgTuning {
        timebase_hz: 10_000_000,
        idle_slice_ticks: 100_000,
        idle_batch_jump: 10_000_000,
        idle_horizon_ticks: 36_000_000_000,
        idle_batch_rounds: 10_000,
        init_marker: Vec::new(),
        early_stop_on_init: false,
    }
}

fn scheduler_free_running_scope(
    platform: Arc<SchedPlatform>,
    hart: SchedHart,
    max_steps: u64,
    slice: u64,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> rhetsim_runtime::FreeRunningScope {
    rhetsim_runtime::FreeRunningScope {
        harts: vec![Box::new(hart)],
        platform,
        config: rhetsim_runtime::mttcg::MttcgConfig {
            enabled: true,
            mode: Some(rhetsim_runtime::mttcg::MttcgMode::Safe),
            clock: rhetsim_runtime::mttcg::MttcgClock::Aggregate,
            slice,
        },
        mode: rhetsim_runtime::mttcg::MttcgMode::Safe,
        tuning: scheduler_tuning(),
        stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        max_steps,
        fence_epoch: Arc::new(AtomicU64::new(0)),
        interactive: false,
        console_out: None,
        all_output: Vec::new(),
        poll_io: None,
        device_poll: None,
        device_next_event: None,
        timeline,
        last_stats: None,
    }
}

#[test]
fn free_running_paused_slices_do_not_spend_instruction_budget() {
    let clock = Arc::new(AtomicU64::new(0));
    let platform = Arc::new(SchedPlatform {
        clock: Arc::clone(&clock),
        idle_advance: false,
    });
    let hart = SchedHart::new(Arc::clone(&clock), 5, true, 100);
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.attach_free_running(
        0,
        scheduler_free_running_scope(Arc::clone(&platform), hart, 5, 2, None),
    );
    scheduler.start_scope(0).expect("start");

    for _ in 0..4 {
        scheduler
            .run_quantum_with_slice(10, 3)
            .expect("paused quantum");
        assert!(
            !scheduler.is_free_running_completed(0),
            "paused slices must not consume max_steps"
        );
        assert_eq!(
            scheduler.free_running_scope(0).expect("scope").harts[0].insn_count(),
            0
        );
    }

    clock.store(100, Ordering::Release);
    let mut guard = 0;
    while !scheduler.is_free_running_completed(0) && guard < 10 {
        scheduler
            .run_quantum_with_slice(10, 3)
            .expect("active quantum");
        guard += 1;
    }
    assert!(scheduler.is_free_running_completed(0));
    assert_eq!(
        scheduler.free_running_scope(0).expect("scope").harts[0].insn_count(),
        5
    );
}

#[test]
fn free_running_zero_max_steps_is_unlimited() {
    let clock = Arc::new(AtomicU64::new(0));
    let platform = Arc::new(SchedPlatform {
        clock: Arc::clone(&clock),
        idle_advance: true,
    });
    let hart = SchedHart::new(Arc::clone(&clock), 7, false, u64::MAX);
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.attach_free_running(0, scheduler_free_running_scope(platform, hart, 0, 2, None));
    scheduler.start_scope(0).expect("start");

    let mut guard = 0;
    while !scheduler.is_free_running_completed(0) && guard < 10 {
        scheduler
            .run_quantum_with_slice(10, 3)
            .expect("active quantum");
        guard += 1;
    }
    assert!(scheduler.is_free_running_completed(0));
    assert_eq!(
        scheduler.free_running_scope(0).expect("scope").harts[0].insn_count(),
        7
    );
}

fn run_free_running_timeline(quantum_ns: u64, slice_steps: u64) -> (String, bool) {
    use rhetsim_core::time::Timeline;

    let clock = Arc::new(AtomicU64::new(0));
    let platform = Arc::new(SchedPlatform {
        clock: Arc::clone(&clock),
        idle_advance: true,
    });
    let hart = SchedHart::new(Arc::clone(&clock), 6, false, u64::MAX);
    let timeline = Timeline::handle(0);
    let mut scheduler = Scheduler::new(quantum_ns);
    scheduler.attach_timeline(Arc::clone(&timeline));
    scheduler.add_scope(0);
    scheduler.attach_free_running(
        0,
        scheduler_free_running_scope(platform, hart, 0, 4, Some(Arc::clone(&timeline))),
    );
    scheduler.start_scope(0).expect("start");
    let mut guard = 0;
    while !scheduler.is_free_running_completed(0) && guard < 20 {
        scheduler
            .run_quantum_with_slice(quantum_ns, slice_steps)
            .expect("quantum");
        guard += 1;
    }
    assert!(scheduler.is_free_running_completed(0));
    let log = timeline.lock().expect("timeline");
    assert!(
        log.is_monotonic(),
        "timeline moved backwards: {:?}",
        log.events()
            .iter()
            .map(|event| (event.kind.as_str(), event.time_ns))
            .collect::<Vec<_>>()
    );
    let observed_mttcg = log
        .observed_events()
        .iter()
        .any(|event| event.kind.starts_with("mttcg."));
    (log.canonical_sha256(), observed_mttcg)
}

#[test]
fn completed_free_running_scope_leaves_deterministic_units_active() {
    let clock = Arc::new(AtomicU64::new(0));
    let platform = Arc::new(SchedPlatform {
        clock: Arc::clone(&clock),
        idle_advance: true,
    });
    let hart = SchedHart::new(Arc::clone(&clock), 0, false, u64::MAX);
    let calls = Arc::new(AtomicU64::new(0));
    let consumed = Arc::new(AtomicU64::new(0));
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.attach_free_running(0, scheduler_free_running_scope(platform, hart, 5, 1, None));
    scheduler.start_scope(0).expect("start free-running scope");
    scheduler.add_unit_in_scope(
        1,
        counting("det0", Arc::clone(&calls), Arc::clone(&consumed)),
    );

    scheduler
        .run_quantum_with_slice(10, 1)
        .expect("first quantum");
    assert!(!scheduler.has_active_free_running());
    assert!(scheduler.has_active_deterministic_units());
    assert!(scheduler.has_active_execution());
    let before = consumed.load(Ordering::Acquire);
    assert_eq!(
        before, 10,
        "deterministic unit runs in the mixed first quantum"
    );

    scheduler
        .run_quantum_with_slice(10, 1)
        .expect("deterministic-only quantum");
    assert_eq!(
        consumed.load(Ordering::Acquire),
        before + 10,
        "deterministic units must keep running after free-running completion"
    );
    assert_eq!(calls.load(Ordering::Acquire), 2);
    assert_eq!(scheduler.now_ns(), 20);
}

#[test]
fn free_running_quantum_syncs_sim_clock_to_guest_timer() {
    let clock = Arc::new(AtomicU64::new(0));
    let platform = Arc::new(SchedPlatform {
        clock: Arc::clone(&clock),
        idle_advance: true,
    });
    let hart = SchedHart::new(Arc::clone(&clock), 5, false, u64::MAX);
    let mut scheduler = Scheduler::new(10);
    scheduler.add_scope(0);
    scheduler.attach_free_running(0, scheduler_free_running_scope(platform, hart, 5, 1, None));
    scheduler.start_scope(0).expect("start");
    scheduler
        .run_quantum_with_slice(10, 2)
        .expect("first quantum");
    let ticks = clock.load(Ordering::Acquire);
    assert!(ticks > 0, "guest timer ticks must drive the sim clock");
    assert_eq!(scheduler.now_ns(), ticks * 100);
    assert_eq!(scheduler.clock().now_ns(), ticks * 100);
    while !scheduler.is_free_running_completed(0) {
        scheduler
            .run_quantum_with_slice(10, 10)
            .expect("drain quantum");
    }
    let ticks = clock.load(Ordering::Acquire);
    assert_eq!(ticks, 5);
    assert_eq!(scheduler.now_ns(), 500);
}

#[test]
fn canonical_timeline_digest_ignores_quantum_and_slice_granularity() {
    let (digest_a, observed_a) = run_free_running_timeline(10, 2);
    let (digest_b, observed_b) = run_free_running_timeline(20, 4);
    assert_eq!(
        digest_a, digest_b,
        "canonical digest must not depend on slice/quantum granularity"
    );
    assert!(observed_a, "MTTCG telemetry should be recorded as observed");
    assert!(observed_b);
}
