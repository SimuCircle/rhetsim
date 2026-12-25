use rhetsim_control::free_running::*;
use rhetsim_core::backend::mttcg::MttcgHart;
use rhetsim_core::backend::mttcg::MttcgPlatform;
use rhetsim_core::boot::BootContext;
use rhetsim_core::error::RhetResult;
use rhetsim_core::unit::Unit;
use rhetsim_core::unit::UnitId;
use rhetsim_runtime::mttcg::MttcgClock;
use rhetsim_runtime::mttcg::MttcgConfig;
use rhetsim_runtime::mttcg::MttcgMode;
use rhetsim_runtime::mttcg::DEFAULT_SLICE;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

struct MockHart {
    index: usize,
    resets: Arc<AtomicUsize>,
    reloads: Arc<AtomicUsize>,
}

impl MttcgHart for MockHart {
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
    fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}
    fn reset_state(&mut self) -> Result<(), String> {
        self.resets.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn reload_boot(&mut self, _boot: &BootContext) -> Result<(), String> {
        self.reloads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

struct MockUnit {
    id: UnitId,
    kind: &'static str,
    resets: Arc<AtomicUsize>,
    hart_index: Option<usize>,
    reset_on_lifecycle: bool,
}

impl Unit for MockUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.resets.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn reset_on_domain_lifecycle(&self) -> bool {
        self.reset_on_lifecycle
    }
}

rhetsim_kit::unit::unit_capabilities! {
    MockUnit {
        mttcg_hart: |this, hart, _platform| {
            this.hart_index.map(|_| {
                Box::new(MockHart {
                    index: hart,
                    resets: Arc::clone(&this.resets),
                    reloads: Arc::new(AtomicUsize::new(0)),
                }) as Box<dyn MttcgHart>
            })
        },
    }
}

fn mock_unit(
    id: &str,
    kind: &'static str,
    mttcg: bool,
    resets: &Arc<AtomicUsize>,
) -> Box<dyn Unit> {
    Box::new(MockUnit {
        id: UnitId::new(id),
        kind,
        resets: Arc::clone(resets),
        hart_index: mttcg.then_some(0),
        reset_on_lifecycle: true,
    })
}

fn mock_lifecycle_exempt_unit(id: &str, resets: &Arc<AtomicUsize>) -> Box<dyn Unit> {
    Box::new(MockUnit {
        id: UnitId::new(id),
        kind: "mock-boundary-view",
        resets: Arc::clone(resets),
        hart_index: None,
        reset_on_lifecycle: false,
    })
}

fn spec(platform: Arc<dyn MttcgPlatform>, hart_base: usize) -> FreeRunningSpec {
    FreeRunningSpec {
        platform,
        config: MttcgConfig {
            enabled: true,
            mode: Some(MttcgMode::Safe),
            clock: MttcgClock::Div,
            slice: DEFAULT_SLICE,
        },
        mode: MttcgMode::Safe,
        tuning: default_free_running_tuning(),
        stop: Arc::new(AtomicBool::new(false)),
        max_steps: 1000,
        interactive: false,
        console_out: None,
        poll_io: None,
        device_poll: None,
        device_next_event: None,
        timeline: None,
        hart_base,
    }
}

#[test]
fn builder_converts_units_and_applies_hart_base() {
    let platform = free_running_platform(2, Vec::new(), Vec::new(), None);
    let resets = Arc::new(AtomicUsize::new(0));
    let scope = build_free_running_scope(
        spec(Arc::clone(&platform), 3),
        vec![
            mock_unit("cpu0", "mock-cpu", true, &resets),
            mock_unit("cpu1", "mock-cpu", true, &resets),
        ],
    )
    .expect("scope");
    assert_eq!(scope.harts.len(), 2);
    assert_eq!(scope.config.mode, Some(MttcgMode::Safe));
    for (offset, hart) in scope.harts.into_iter().enumerate() {
        let any = hart.into_any();
        let mock = any.downcast::<MockHart>().expect("mock hart roundtrip");
        assert_eq!(mock.index, 3 + offset);
    }
}

#[test]
fn builder_rejects_units_without_mttcg() {
    let platform = free_running_platform(1, Vec::new(), Vec::new(), None);
    let resets = Arc::new(AtomicUsize::new(0));
    let error = build_free_running_scope(
        spec(platform, 0),
        vec![mock_unit("cpu0", "mock-cpu", false, &resets)],
    )
    .err()
    .expect("must reject");
    assert!(error.contains("does not support MTTCG"), "{error}");
}

#[test]
fn lifecycle_discards_units_and_harts_but_skips_boundary_views() {
    let dev_resets = Arc::new(AtomicUsize::new(0));
    let view_resets = Arc::new(AtomicUsize::new(0));
    let hart_resets = Arc::new(AtomicUsize::new(0));
    let hart_reloads = Arc::new(AtomicUsize::new(0));
    let lifecycle = build_domain_lifecycle(
        vec![
            Arc::new(Mutex::new(mock_unit(
                "dev0",
                "mock-dev",
                false,
                &dev_resets,
            ))),
            Arc::new(Mutex::new(mock_lifecycle_exempt_unit(
                "view0",
                &view_resets,
            ))),
        ],
        Vec::new(),
        || Ok(None),
    );
    let mut harts = vec![Box::new(MockHart {
        index: 0,
        resets: Arc::clone(&hart_resets),
        reloads: Arc::clone(&hart_reloads),
    }) as Box<dyn MttcgHart>];
    lifecycle.power_off(&mut harts).expect("power off");
    assert_eq!(dev_resets.load(Ordering::SeqCst), 1);
    // The boundary view is reset by the boundary state machine itself.
    assert_eq!(view_resets.load(Ordering::SeqCst), 0);
    assert_eq!(hart_resets.load(Ordering::SeqCst), 1);
    assert_eq!(hart_reloads.load(Ordering::SeqCst), 0);
}

#[test]
fn lifecycle_cold_boot_reloads_a_fresh_context_each_time() {
    let dev_resets = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let provider_calls = Arc::clone(&calls);
    let lifecycle = build_domain_lifecycle(
        vec![Arc::new(Mutex::new(mock_unit(
            "dev0",
            "mock-dev",
            false,
            &dev_resets,
        )))],
        Vec::new(),
        move || {
            provider_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some(BootContext::default()))
        },
    );
    let hart_resets = Arc::new(AtomicUsize::new(0));
    let hart_reloads = Arc::new(AtomicUsize::new(0));
    let mut harts = vec![Box::new(MockHart {
        index: 0,
        resets: Arc::clone(&hart_resets),
        reloads: Arc::clone(&hart_reloads),
    }) as Box<dyn MttcgHart>];
    lifecycle.cold_boot(&mut harts).expect("cold boot");
    lifecycle.cold_boot(&mut harts).expect("cold boot again");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "provider re-runs per cold boot"
    );
    assert_eq!(hart_reloads.load(Ordering::SeqCst), 2);
}

struct MockConsoleIo {
    output: Vec<u8>,
}

impl MockConsoleIo {
    fn new(output: &[u8]) -> Self {
        Self {
            output: output.to_vec(),
        }
    }
}

impl rhetsim_core::host::ConsoleIo for MockConsoleIo {
    fn take_output(&self) -> Vec<u8> {
        self.output.clone()
    }
    fn push_input(&self, _data: &[u8]) {}
    fn has_input(&self) -> bool {
        false
    }
    fn set_console(&self, _enable: bool) {}
    fn set_wake_hook(&self, _hook: Option<rhetsim_core::wake::WakeHook>) {}
}

struct MockConsoleUnit {
    id: UnitId,
    kind: &'static str,
    console: Arc<MockConsoleIo>,
}

impl Unit for MockConsoleUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }
}

rhetsim_kit::unit::unit_capabilities! {
    MockConsoleUnit {
        console_io: |this| {
            Some(Arc::clone(&this.console) as Arc<dyn rhetsim_core::host::ConsoleIo>)
        },
    }
}

#[derive(Default)]
struct MockExitSink {
    request: Mutex<Option<rhetsim_core::host::ExitRequest>>,
}

impl MockExitSink {
    fn request(&self, kind: rhetsim_core::host::ExitKind) {
        *self.request.lock().expect("lock") =
            Some(rhetsim_core::host::ExitRequest { kind, code: None });
    }
}

impl rhetsim_core::host::ShutdownSink for MockExitSink {
    fn take_exit_request(&self) -> Option<rhetsim_core::host::ExitRequest> {
        self.request.lock().expect("lock").take()
    }
}

struct MockExitUnit {
    id: UnitId,
    kind: &'static str,
    sink: Arc<MockExitSink>,
}

impl Unit for MockExitUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }
}

rhetsim_kit::unit::unit_capabilities! {
    MockExitUnit {
        shutdown_sink: |this| {
            Some(Arc::clone(&this.sink) as Arc<dyn rhetsim_core::host::ShutdownSink>)
        },
    }
}

fn endpoint_catalog(
    classes: &[(&str, &[rhetsim_kit::ComponentRole])],
) -> rhetsim_kit::ComponentCatalog {
    let mut catalog = rhetsim_kit::ComponentCatalog::default();
    for (kind, roles) in classes {
        let class = rhetsim_kit::ComponentClass::builder(*kind, rhetsim_kit::ComponentCategory::Io)
            .roles(roles)
            .unit_factory(|_| {
                Err(rhetsim_core::error::RhetError::InvalidConfig(
                    "probe".into(),
                ))
            })
            .build()
            .expect("endpoint class");
        catalog.insert(class).expect("insert endpoint class");
    }
    catalog
}

fn endpoint_domain(units: Vec<Box<dyn Unit>>) -> rhetsim_realizer::DomainRuntime {
    let path = rhetsim_kit::DomainPath::root();
    let mut registry = rhetsim_kit::registry::ScopedUnitRegistry::new(path.clone());
    for unit in units {
        registry.register(unit).expect("register unit");
    }
    rhetsim_realizer::DomainRuntime {
        path,
        parent: None,
        units: registry,
        buses: rhetsim_realizer::BusSet::new(),
        host_memory: Default::default(),
        irq_router: rhetsim_core::bus::irq_bus::IrqRouter::new(),
        execution: rhetsim_kit::execution::ResolvedExecution {
            binding: rhetsim_kit::execution::ExecutionBinding::Inherit,
            scope: None,
            mode: None,
        },
        clock: None,
        shared_devices: None,
        shared_providers: Vec::new(),
        shared_timers: Vec::new(),
        components: Vec::new(),
        unrealized: false,
    }
}

#[test]
fn discover_console_requires_console_role_and_respects_preferred_order() {
    let raw = Arc::new(MockConsoleIo::new(b"raw"));
    let a = Arc::new(MockConsoleIo::new(b"console-a"));
    let b = Arc::new(MockConsoleIo::new(b"console-b"));
    let domain = endpoint_domain(vec![
        Box::new(MockConsoleUnit {
            id: UnitId::new("raw"),
            kind: "raw-console",
            console: Arc::clone(&raw),
        }),
        Box::new(MockConsoleUnit {
            id: UnitId::new("console-a"),
            kind: "console-kind",
            console: Arc::clone(&a),
        }),
        Box::new(MockConsoleUnit {
            id: UnitId::new("console-b"),
            kind: "console-kind",
            console: b,
        }),
    ]);
    let catalog = endpoint_catalog(&[
        ("raw-console", &[]),
        ("console-kind", &[rhetsim_kit::ComponentRole::Console]),
    ]);
    let preferred = [
        UnitId::new("raw"),
        UnitId::new("console-b"),
        UnitId::new("console-a"),
    ];
    let selected = discover_console(&domain, &preferred, Some(&catalog)).expect("console");
    assert_eq!(selected.take_output(), b"console-b");
    let preferred = [UnitId::new("console-a"), UnitId::new("console-b")];
    let selected = discover_console(&domain, &preferred, Some(&catalog)).expect("console");
    assert_eq!(selected.take_output(), b"console-a");
    // Without catalog metadata the capability fallback still works.
    assert!(discover_console(&domain, &[], None).is_some());
}

#[test]
fn discover_shutdown_sinks_requires_role_and_respects_preferred_order() {
    let raw = Arc::new(MockExitSink::default());
    let a = Arc::new(MockExitSink::default());
    let b = Arc::new(MockExitSink::default());
    let domain = endpoint_domain(vec![
        Box::new(MockExitUnit {
            id: UnitId::new("raw"),
            kind: "raw-exit",
            sink: Arc::clone(&raw),
        }),
        Box::new(MockExitUnit {
            id: UnitId::new("sink-a"),
            kind: "exit-kind",
            sink: Arc::clone(&a),
        }),
        Box::new(MockExitUnit {
            id: UnitId::new("sink-b"),
            kind: "exit-kind",
            sink: Arc::clone(&b),
        }),
    ]);
    let catalog = endpoint_catalog(&[
        ("raw-exit", &[]),
        ("exit-kind", &[rhetsim_kit::ComponentRole::ShutdownSink]),
    ]);
    raw.request(rhetsim_core::host::ExitKind::Failure);
    b.request(rhetsim_core::host::ExitKind::PowerOff);
    a.request(rhetsim_core::host::ExitKind::Reset);
    let preferred = [
        UnitId::new("raw"),
        UnitId::new("sink-b"),
        UnitId::new("sink-a"),
    ];
    let sinks = discover_shutdown_sinks(&domain, &preferred, Some(&catalog));
    assert_eq!(sinks.len(), 2);
    assert_eq!(
        sinks[0].take_exit_request(),
        Some(rhetsim_core::host::ExitRequest {
            kind: rhetsim_core::host::ExitKind::PowerOff,
            code: None,
        })
    );
    assert_eq!(
        sinks[1].take_exit_request(),
        Some(rhetsim_core::host::ExitRequest {
            kind: rhetsim_core::host::ExitKind::Reset,
            code: None,
        })
    );
    assert!(raw.request.lock().expect("lock").is_some());
}

struct MockSharedTimer {
    clock: Arc<AtomicU64>,
}

impl rhetsim_core::irq::TimerSource for MockSharedTimer {
    fn time_ticks(&self) -> u64 {
        self.clock.load(Ordering::Acquire)
    }

    fn tick(&self, steps: u64) {
        self.clock.fetch_add(steps, Ordering::AcqRel);
    }

    fn shared_clock(&self) -> Option<Arc<AtomicU64>> {
        Some(Arc::clone(&self.clock))
    }
}

#[test]
fn shared_group_clock_does_not_double_divide_and_keeps_frac_remainder() {
    let clock = Arc::new(AtomicU64::new(0));
    let timer = Arc::new(MockSharedTimer {
        clock: Arc::clone(&clock),
    });
    let group = FreeRunningPlatformGroup::new(Vec::new(), vec![timer], None);
    let first = group.platform(2, None, true);
    let second = group.platform(2, None, true);

    // Aggregate: each scope contributes its retired steps once, with no
    // extra total-group-hart divisor.
    first.tick(2);
    second.tick(2);
    assert_eq!(clock.load(Ordering::Acquire), 4);

    // Div: each scope divides by its own active hart count and retains the
    // fractional remainder across short slices.
    first.tick_div(1, 2);
    assert_eq!(clock.load(Ordering::Acquire), 4);
    first.tick_div(1, 2);
    assert_eq!(clock.load(Ordering::Acquire), 5);
    second.tick_div(1, 2);
    assert_eq!(clock.load(Ordering::Acquire), 5);
    second.tick_div(1, 2);
    assert_eq!(clock.load(Ordering::Acquire), 6);
    first.tick_div(1, 2);
    assert_eq!(clock.load(Ordering::Acquire), 6);
    first.tick_div(1, 2);
    assert_eq!(clock.load(Ordering::Acquire), 7);
}

struct MockIrqProvider {
    lines: Vec<rhetsim_core::irq::IrqLineDesc>,
    wake_hook: Mutex<Option<rhetsim_core::wake::WakeHook>>,
    wake_installs: AtomicUsize,
    smp_claim: AtomicBool,
    smp_claim_events: AtomicUsize,
}

impl MockIrqProvider {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            wake_hook: Mutex::new(None),
            wake_installs: AtomicUsize::new(0),
            smp_claim: AtomicBool::new(false),
            smp_claim_events: AtomicUsize::new(0),
        }
    }

    fn fire_wake(&self) {
        let hook = self.wake_hook.lock().expect("wake hook").clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}

impl rhetsim_core::irq::IrqProvider for MockIrqProvider {
    fn irq_lines(&self) -> &[rhetsim_core::irq::IrqLineDesc] {
        &self.lines
    }

    fn line(
        &self,
        _hart: u32,
        _id: &rhetsim_core::irq::IrqLineId,
    ) -> Option<Arc<dyn rhetsim_core::irq::IrqLineSource>> {
        None
    }

    fn set_smp_claim(&self, enabled: bool) {
        self.smp_claim.store(enabled, Ordering::Release);
        self.smp_claim_events.fetch_add(1, Ordering::AcqRel);
    }

    fn set_wake_hook(&self, hook: Option<rhetsim_core::wake::WakeHook>) {
        self.wake_installs.fetch_add(1, Ordering::AcqRel);
        *self.wake_hook.lock().expect("wake hook") = hook;
    }
}

#[test]
fn shared_group_fans_out_wake_hooks_and_reference_counts_smp_claim() {
    let provider = Arc::new(MockIrqProvider::new());
    let group = FreeRunningPlatformGroup::new(
        vec![Arc::clone(&provider) as Arc<dyn rhetsim_core::irq::IrqProvider>],
        Vec::new(),
        None,
    );
    let first = group.platform(1, None, true);
    let second = group.platform(1, None, true);

    let first_wakes = Arc::new(AtomicUsize::new(0));
    let second_wakes = Arc::new(AtomicUsize::new(0));
    {
        let first_wakes = Arc::clone(&first_wakes);
        first.set_wake_hook(Some(Arc::new(move || {
            first_wakes.fetch_add(1, Ordering::AcqRel);
        })));
    }
    {
        let second_wakes = Arc::clone(&second_wakes);
        second.set_wake_hook(Some(Arc::new(move || {
            second_wakes.fetch_add(1, Ordering::AcqRel);
        })));
    }
    provider.fire_wake();
    assert_eq!(first_wakes.load(Ordering::Acquire), 1);
    assert_eq!(second_wakes.load(Ordering::Acquire), 1);

    // Clearing one scope's slot must not clear the sibling's hook.
    first.set_wake_hook(None);
    provider.fire_wake();
    assert_eq!(first_wakes.load(Ordering::Acquire), 1);
    assert_eq!(second_wakes.load(Ordering::Acquire), 2);
    let installs = provider.wake_installs.load(Ordering::Acquire);
    assert!(
        installs >= 1,
        "group installs the fanout hook on the provider"
    );

    // SMP claim stays enabled until every scope releases it.
    first.set_smp_claim(true);
    assert!(provider.smp_claim.load(Ordering::Acquire));
    second.set_smp_claim(true);
    first.set_smp_claim(false);
    assert!(provider.smp_claim.load(Ordering::Acquire));
    second.set_smp_claim(false);
    assert!(!provider.smp_claim.load(Ordering::Acquire));
}

#[test]
fn shared_group_idle_advance_requires_all_slots_parked_and_elects_a_leader() {
    let group = FreeRunningPlatformGroup::new(Vec::new(), Vec::new(), None);
    let first = group.platform(1, None, true);
    let second = group.platform(1, None, true);
    let boot = group.platform(1, None, false);

    assert!(!first.idle_advance_allowed());
    first.enter_scope_slice();
    second.enter_scope_slice();
    boot.enter_scope_slice();
    boot.set_all_harts_parked(true);
    assert!(
        !boot.idle_advance_allowed(),
        "boot shared groups keep per-slice idle advance disabled"
    );
    boot.leave_scope_slice();

    first.set_all_harts_parked(true);
    second.set_all_harts_parked(false);
    assert!(
        !first.idle_advance_allowed(),
        "a parked scope must not advance while a sibling still runs"
    );
    assert!(!second.idle_advance_allowed());

    second.set_all_harts_parked(true);
    assert!(first.idle_advance_allowed(), "lowest parked slot is leader");
    assert!(!second.idle_advance_allowed());

    first.leave_scope_slice();
    assert!(
        second.idle_advance_allowed(),
        "next parked slot becomes leader once the first is inactive"
    );
}

#[test]
fn serialized_timing_poller_keeps_concurrent_shared_polls_monotonic() {
    let clock = Arc::new(AtomicU64::new(0));
    let timer = Arc::new(MockSharedTimer {
        clock: Arc::clone(&clock),
    });
    let coordinator =
        Arc::new(rhetsim_core::bus::timing_coordinator::TimingCoordinator::new("shared-poll"));
    let poller = Arc::new(rhetsim_control::SerializedTimingPoller::new(coordinator));
    let mut threads = Vec::new();
    for _ in 0..4 {
        let poller = Arc::clone(&poller);
        let timer = Arc::clone(&timer);
        let clock = Arc::clone(&clock);
        threads.push(std::thread::spawn(move || {
            for _ in 0..250 {
                clock.fetch_add(1, Ordering::AcqRel);
                poller
                    .advance_ticks(timer.as_ref(), 10)
                    .expect("serialized poll must never move time backwards");
            }
        }));
    }
    for thread in threads {
        thread.join().expect("poll thread");
    }
}

#[test]
fn shared_group_idle_advance_is_atomic_with_activity_transitions() {
    let clock = Arc::new(AtomicU64::new(0));
    let timer = Arc::new(MockSharedTimer {
        clock: Arc::clone(&clock),
    });
    let group = FreeRunningPlatformGroup::new(Vec::new(), vec![timer], None);
    let first = group.platform(1, None, true);
    let second = group.platform(1, None, true);
    first.enter_scope_slice();
    second.enter_scope_slice();
    first.set_all_harts_parked(true);
    second.set_all_harts_parked(false);
    assert!(
        !first.try_advance_idle_clock(7),
        "a running sibling blocks idle clock advancement"
    );
    assert_eq!(clock.load(Ordering::Acquire), 0);

    second.set_all_harts_parked(true);
    assert!(
        !second.try_advance_idle_clock(7),
        "only the leader advances"
    );
    assert!(first.try_advance_idle_clock(7));
    assert_eq!(clock.load(Ordering::Acquire), 7);

    first.leave_scope_slice();
    assert!(
        second.try_advance_idle_clock(3),
        "next parked slot becomes leader"
    );
    assert_eq!(clock.load(Ordering::Acquire), 10);
}

struct RecordingBoundarySync {
    calls: Mutex<Vec<u64>>,
    next_event: Option<u64>,
}

impl rhetsim_kit::BoundarySync for RecordingBoundarySync {
    fn sync(&self, time_ns: u64) -> rhetsim_core::error::RhetResult<()> {
        self.calls.lock().expect("calls").push(time_ns);
        Ok(())
    }

    fn next_event_ns(&self) -> Option<u64> {
        self.next_event
    }
}

#[test]
fn boundary_sync_poller_deduplicates_and_tracks_next_event() {
    let handle = Arc::new(RecordingBoundarySync {
        calls: Mutex::new(Vec::new()),
        next_event: Some(123),
    });
    let poller = rhetsim_control::BoundarySyncPoller::from_handles(vec![
        handle.clone() as Arc<dyn rhetsim_kit::BoundarySync>
    ]);
    assert!(!poller.is_empty());
    assert_eq!(poller.next_event_ns(), Some(123));
    poller.sync_to(10).expect("sync 10");
    poller.sync_to(10).expect("idempotent sync 10");
    poller.sync_to(20).expect("sync 20");
    poller.sync_to(15).expect("stale snapshot is a no-op");
    assert_eq!(*handle.calls.lock().expect("calls"), vec![10, 20]);
}

struct StrictBoundarySync {
    last: Mutex<Option<u64>>,
    calls: Mutex<Vec<u64>>,
}

impl rhetsim_kit::BoundarySync for StrictBoundarySync {
    fn sync(&self, time_ns: u64) -> rhetsim_core::error::RhetResult<()> {
        let mut last = self.last.lock().expect("last");
        if last.is_some_and(|previous| time_ns < previous) {
            return Err(rhetsim_core::error::RhetError::ProtocolError(format!(
                "sync time {time_ns} went backwards"
            )));
        }
        *last = Some(time_ns);
        self.calls.lock().expect("calls").push(time_ns);
        Ok(())
    }

    fn next_event_ns(&self) -> Option<u64> {
        None
    }
}

#[test]
fn stale_boundary_sync_snapshot_is_a_noop_without_protocol_error() {
    let handle = Arc::new(StrictBoundarySync {
        last: Mutex::new(None),
        calls: Mutex::new(Vec::new()),
    });
    let poller = rhetsim_control::BoundarySyncPoller::from_handles(vec![
        handle.clone() as Arc<dyn rhetsim_kit::BoundarySync>
    ]);
    poller.sync_to(100).expect("sync 100");
    poller
        .sync_to(40)
        .expect("stale timer snapshot must be a no-op, not ProtocolError");
    poller.sync_to(100).expect("same snapshot is a no-op");
    poller.sync_to(120).expect("advance 120");
    assert_eq!(*handle.calls.lock().expect("calls"), vec![100, 120]);
}

#[test]
fn arm_cpu_does_not_support_mttcg_scope() {
    let platform = free_running_platform(1, Vec::new(), Vec::new(), None);
    let cpu = rhetsim_cpu_arm::ArmCpu::with_bus(
        "arm0",
        Arc::new(rhetsim_core::bus::mem_bus::MemBus::new("empty-arm-bus")),
        0,
    );
    let error = build_free_running_scope(spec(platform, 0), vec![Box::new(cpu) as Box<dyn Unit>])
        .err()
        .expect("ARM must not expose MTTCG hart capability");
    assert!(error.contains("does not support MTTCG"), "{error}");
    assert!(error.contains("arm0"), "{error}");
}
