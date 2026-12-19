use rhetsim_control::free_running::*;
use rhetsim_core::backend::mttcg::MttcgHart;
use rhetsim_core::backend::mttcg::MttcgPlatform;
use rhetsim_core::boot::BootContext;
use rhetsim_core::error::OmniResult;
use rhetsim_core::unit::Unit;
use rhetsim_core::unit::UnitCaps;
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
}

impl Unit for MockUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE
    }
    fn reset(&mut self) -> OmniResult<()> {
        self.resets.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn into_mttcg_hart(
        self: Box<Self>,
        hart: usize,
        _platform: Arc<dyn MttcgPlatform>,
    ) -> Option<Box<dyn MttcgHart>> {
        self.hart_index.map(|_| {
            Box::new(MockHart {
                index: hart,
                resets: Arc::clone(&self.resets),
                reloads: Arc::new(AtomicUsize::new(0)),
            }) as Box<dyn MttcgHart>
        })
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
            Arc::new(Mutex::new(mock_unit(
                "view0",
                BOUNDARY_VIEW_KIND,
                false,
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
