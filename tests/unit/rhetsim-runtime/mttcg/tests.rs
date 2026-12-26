use rhetsim_core::wake::WakeHook;
use rhetsim_runtime::mttcg::*;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;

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
    direct_allowed: bool,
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
            direct_allowed: false,
        }
    }

    fn with_direct_allowed(num_harts: usize) -> Self {
        Self {
            direct_allowed: true,
            ..Self::with_harts(num_harts)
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

    fn direct_memory_allowed(&self) -> bool {
        self.direct_allowed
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
fn effective_mode_is_always_safe() {
    let explicit = MttcgConfig {
        mode: Some(MttcgMode::Safe),
        ..config()
    };
    assert_eq!(explicit.effective_mode(true), MttcgMode::Safe);
    let automatic = MttcgConfig {
        mode: None,
        ..config()
    };
    assert_eq!(automatic.effective_mode(true), MttcgMode::Safe);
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
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1000,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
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
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1000,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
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
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::clone(&epoch),
        },
    );
    result.expect("slice 1");
    assert_eq!(epoch.load(Ordering::Acquire), 1, "slice 1 bumps the epoch");
    // Slice 2: the same caller-owned epoch is handed back in; a rebuilt
    // engine must see the slice-1 value instead of a fresh zero.
    let (harts, result) = run_mttcg_boot(
        harts,
        Arc::clone(&platform),
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::clone(&epoch),
        },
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
        fn set_atomic_monitor(&mut self, monitor: Option<Arc<dyn std::any::Any + Send + Sync>>) {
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
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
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
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1000,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    let Err(error) = result else {
        panic!("zero harts must fail");
    };
    assert!(error.contains("at least one hart"), "{error}");
}

struct StepHart {
    executed: u64,
    limit: u64,
    halted: bool,
    overrun_once: u64,
    direct_memory_cleared: Option<Arc<AtomicBool>>,
}

impl StepHart {
    fn new(limit: u64) -> Self {
        Self {
            executed: 0,
            limit,
            halted: false,
            overrun_once: 0,
            direct_memory_cleared: None,
        }
    }

    fn with_direct_memory_tracker(mut self, cleared: Arc<AtomicBool>) -> Self {
        self.direct_memory_cleared = Some(cleared);
        self
    }

    fn with_overrun(mut self, extra: u64) -> Self {
        self.overrun_once = extra;
        self
    }
}

impl MttcgHart for StepHart {
    fn exec(&mut self, slice: u64) -> Result<u64, String> {
        if self.halted {
            return Ok(0);
        }
        let mut steps = slice.min(self.limit.saturating_sub(self.executed));
        if self.overrun_once > 0 {
            steps += self.overrun_once;
            self.overrun_once = 0;
        }
        self.executed += steps;
        if self.executed >= self.limit {
            self.halted = true;
        }
        Ok(steps)
    }

    fn is_halted(&self) -> bool {
        self.halted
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
        self.executed
    }

    fn pc(&self) -> u64 {
        0
    }

    fn wake_deadline(&self, _horizon: u64) -> u64 {
        u64::MAX
    }

    fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}

    fn disable_direct_memory(&mut self) {
        if let Some(cleared) = &self.direct_memory_cleared {
            cleared.store(true, Ordering::Release);
        }
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

#[test]
fn free_running_engine_disables_direct_memory_when_shared_policy_is_off() {
    let cleared = Arc::new(AtomicBool::new(false));
    let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
    let harts: Vec<Box<dyn MttcgHart>> = vec![Box::new(
        StepHart::new(2).with_direct_memory_tracker(Arc::clone(&cleared)),
    )];
    let mut config = config();
    config.enabled = false;
    let (_, result) = run_mttcg_boot(
        harts,
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 2,
            interactive: false,
            config: &config,
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    assert_eq!(result.expect("single-hart run").steps, 2);
    assert!(
        cleared.load(Ordering::Acquire),
        "worker-thread execution must clear raw direct-memory handles even when config.enabled is false"
    );
}

#[test]
fn direct_memory_lease_requires_single_hart_platform_allowance() {
    let run = |harts: usize, config_enabled: bool, platform_allowed: bool| {
        let cleared = Arc::new(AtomicBool::new(false));
        let platform: Arc<dyn MttcgPlatform> = Arc::new(if platform_allowed {
            TestPlatform::with_direct_allowed(harts)
        } else {
            TestPlatform::with_harts(harts)
        });
        let mut harts_vec: Vec<Box<dyn MttcgHart>> = Vec::new();
        for _ in 0..harts {
            harts_vec.push(Box::new(
                StepHart::new(1).with_direct_memory_tracker(Arc::clone(&cleared)),
            ));
        }
        let mut config = config();
        config.enabled = config_enabled;
        let (_, result) = run_mttcg_boot(
            harts_vec,
            platform,
            rhetsim_runtime::mttcg::MttcgBootSpec {
                stop: Arc::new(AtomicBool::new(false)),
                max_steps: harts as u64,
                interactive: false,
                config: &config,
                mode: MttcgMode::Safe,
                tuning: &tuning(),
                console_out: &mut None,
                all_output: &mut Vec::new(),
                poll_io: None,
                device_poll: None,
                device_next_event: None,
                timeline: None,
                fence_epoch: Arc::new(AtomicU64::new(0)),
            },
        );
        result.expect("run");
        cleared.load(Ordering::Acquire)
    };

    assert!(
        !run(1, false, true),
        "single-hart platform-granted lease keeps direct memory"
    );
    assert!(
        run(1, false, false),
        "platform default must not grant a direct-memory lease"
    );
    assert!(
        run(2, false, true),
        "multi-hart execution silently drops direct memory"
    );
    assert!(
        run(1, true, true),
        "shared-monitor MTTCG drops direct memory"
    );
}

#[test]
fn slice_budget_records_backend_overrun() {
    let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
    let harts: Vec<Box<dyn MttcgHart>> = vec![Box::new(StepHart::new(100).with_overrun(5))];
    let mut config = config();
    config.slice = 10;
    let (_, result) = run_mttcg_boot(
        harts,
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 10,
            interactive: false,
            config: &config,
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    let stats = result.expect("overrun run");
    assert_eq!(stats.steps, 15);
    assert_eq!(stats.overrun, 5);
}

#[test]
fn zero_max_steps_runs_until_hart_halts() {
    let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
    let harts: Vec<Box<dyn MttcgHart>> = vec![Box::new(StepHart::new(12))];
    let mut config = config();
    config.slice = 4;
    let (restored, result) = run_mttcg_boot(
        harts,
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 0,
            interactive: false,
            config: &config,
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    let stats = result.expect("unlimited run should finish when hart halts");
    assert_eq!(stats.steps, 12);
    assert_eq!(restored.len(), 1);
    assert!(restored[0].is_halted());
}

#[test]
fn max_steps_caps_aggregate_slice_instructions() {
    let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
    let harts: Vec<Box<dyn MttcgHart>> = vec![Box::new(StepHart::new(1000))];
    let mut config = config();
    config.slice = 1024;
    let (_, result) = run_mttcg_boot(
        harts,
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 10,
            interactive: false,
            config: &config,
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    let stats = result.expect("budgeted run");
    assert_eq!(stats.steps, 10);
}

#[test]
fn mttcg_timeline_events_stay_monotonic_across_slices() {
    use rhetsim_core::time::{ClockDomain, Timeline};

    let timeline = Timeline::handle(0);
    let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
    let mut harts: Vec<Box<dyn MttcgHart>> = vec![Box::new(HaltHart { pc: 0x1000 })];
    let (restored, result) = run_mttcg_boot(
        harts,
        Arc::clone(&platform),
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: Some(Arc::clone(&timeline)),
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    harts = restored;
    result.expect("first slice");
    timeline
        .lock()
        .expect("timeline")
        .record(10, ClockDomain::Sim, "scheduler.quantum", "slice=2");
    let (_, result) = run_mttcg_boot(
        harts,
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 1,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: Some(Arc::clone(&timeline)),
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    result.expect("second slice");
    let log = timeline.lock().expect("timeline");
    assert!(
        log.is_monotonic(),
        "timeline moved backwards: {:?}",
        log.events()
            .iter()
            .map(|event| (event.kind.as_str(), event.time_ns))
            .collect::<Vec<_>>()
    );
    assert!(
        !log.canonical_events()
            .iter()
            .any(|event| event.kind.starts_with("mttcg.")),
        "MTTCG slice telemetry must stay out of the canonical digest"
    );
}

struct ExternalWaitHart {
    waiting: bool,
    pending: bool,
    executed: Arc<AtomicU64>,
    syncs: Arc<AtomicU64>,
}

impl MttcgHart for ExternalWaitHart {
    fn exec(&mut self, _slice: u64) -> Result<u64, String> {
        self.executed.fetch_add(1, Ordering::AcqRel);
        Ok(1)
    }

    fn is_halted(&self) -> bool {
        false
    }

    fn is_waiting_for_interrupt(&self) -> bool {
        self.waiting
    }

    fn sync_interrupts(&mut self) {
        self.syncs.fetch_add(1, Ordering::AcqRel);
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
        self.executed.load(Ordering::Acquire)
    }

    fn pc(&self) -> u64 {
        0
    }

    fn wake_deadline(&self, _horizon: u64) -> u64 {
        u64::MAX
    }

    fn has_external_wake_source(&self) -> bool {
        true
    }

    fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

#[test]
fn external_only_wfi_parks_instead_of_busy_nop_execution() {
    let platform: Arc<dyn MttcgPlatform> = Arc::new(TestPlatform::with_harts(1));
    let executed = Arc::new(AtomicU64::new(0));
    let syncs = Arc::new(AtomicU64::new(0));
    let hart = ExternalWaitHart {
        waiting: true,
        pending: false,
        executed: Arc::clone(&executed),
        syncs: Arc::clone(&syncs),
    };
    let (restored, result) = run_mttcg_boot(
        vec![Box::new(hart) as Box<dyn MttcgHart>],
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 5,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    let stats = result.expect("external-only WFI run");
    assert!(stats.paused, "external-only WFI returns a paused slice");
    assert_eq!(stats.steps, 0);
    assert_eq!(
        executed.load(Ordering::Acquire),
        0,
        "WFI must not be resumed as a NOP busy loop"
    );
    assert!(
        syncs.load(Ordering::Acquire) >= 1,
        "lines polled before park"
    );
    assert!(restored[0].is_waiting_for_interrupt());
}

struct DivHart {
    executed: u64,
    limit: u64,
    waiting: bool,
    external: bool,
    waiting_flag: bool,
}

impl DivHart {
    fn running(limit: u64) -> Self {
        Self {
            executed: 0,
            limit,
            waiting: false,
            external: false,
            waiting_flag: false,
        }
    }

    fn external_wait() -> Self {
        Self {
            executed: 0,
            limit: u64::MAX,
            waiting: true,
            external: true,
            waiting_flag: true,
        }
    }
}

impl MttcgHart for DivHart {
    fn exec(&mut self, slice: u64) -> Result<u64, String> {
        if self.executed >= self.limit {
            return Ok(0);
        }
        let steps = slice.min(self.limit - self.executed);
        self.executed += steps;
        Ok(steps)
    }

    fn is_halted(&self) -> bool {
        !self.waiting && self.executed >= self.limit
    }

    fn is_waiting_for_interrupt(&self) -> bool {
        self.waiting
    }

    fn sync_interrupts(&mut self) {
        self.waiting = self.waiting_flag;
    }

    fn wake_from_wfi(&mut self) -> bool {
        false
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
        u64::MAX
    }

    fn has_external_wake_source(&self) -> bool {
        self.external
    }

    fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

struct DivPlatform {
    clock: Arc<AtomicU64>,
    active_seen: Arc<std::sync::Mutex<Vec<u64>>>,
}

impl MttcgPlatform for DivPlatform {
    fn num_harts(&self) -> usize {
        2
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

    fn tick_div(&self, _steps: u64, active_harts: u64) {
        self.active_seen
            .lock()
            .expect("active log")
            .push(active_harts);
    }

    fn set_wake_hook(&self, _hook: Option<WakeHook>) {}

    fn set_smp_claim(&self, _enabled: bool) {}

    fn take_uart_output(&self) -> Vec<u8> {
        Vec::new()
    }
}

#[test]
fn div_clock_excludes_parked_harts_from_active_count() {
    let active_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let platform = Arc::new(DivPlatform {
        clock: Arc::new(AtomicU64::new(0)),
        active_seen: Arc::clone(&active_seen),
    });
    let harts: Vec<Box<dyn MttcgHart>> = vec![
        Box::new(DivHart::external_wait()),
        Box::new(DivHart::running(3)),
    ];
    let (_, result) = run_mttcg_boot(
        harts,
        platform,
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: 3,
            interactive: false,
            config: &config(),
            mode: MttcgMode::Safe,
            tuning: &tuning(),
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    let stats = result.expect("div run");
    assert_eq!(stats.steps, 3);
    let seen = active_seen.lock().expect("active log");
    assert!(!seen.is_empty(), "running hart must drive the clock");
    assert!(
        seen.iter().all(|active| *active == 1),
        "parked sibling must not be counted as active: {seen:?}"
    );
}

#[test]
fn ticks_to_ns_uses_exact_u128_math_for_non_divisible_timebases() {
    let mut tuning = tuning();
    tuning.timebase_hz = 3_333_333;
    // The old integer ratio (1e9 / hz = 300) produced 999_999_900 here.
    assert_eq!(tuning.ticks_to_ns(3_333_333), 1_000_000_000);
    assert_eq!(tuning.ticks_to_ns(1), 300);
    tuning.timebase_hz = 24_000_000;
    assert_eq!(tuning.ticks_to_ns(24_000_000), 1_000_000_000);
    assert_eq!(tuning.ticks_to_ns(u64::MAX), u64::MAX);
}
