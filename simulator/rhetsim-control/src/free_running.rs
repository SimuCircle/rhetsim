//! Build Scheduler free-running scopes for realized domains.
//!
//! Components expose free-running support through foundation contracts
//! (`Unit::into_mttcg_hart`, `IrqProvider`/`TimerSource`, `ConsoleIo`), so the control
//! plane can assemble a scope without depending on concrete component crates.
//!
//! This module is the single scope/lifecycle builder for both execution
//! paths: the generic control flow (via [`build_domain_scopes`]) and the CLI
//! boot adapter (via [`build_free_running_scope`] + [`build_domain_lifecycle`]).
//! Concrete CPU configuration (JIT switch, DRAM direct mapping, boot
//! handoff) stays in the entry adapter, which hands the builder plain
//! `Box<dyn Unit>` values.

use crate::execute::UnitArc;
use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_core::boot::BootContext;
use rhetsim_core::host::ConsoleIo;
use rhetsim_core::irq::{IrqProvider, TimerSource};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_core::wake::WakeHook;
use rhetsim_kit::{ComponentCatalog, ExecutionScopeKind, ScopeId};
use rhetsim_realizer::{prepare_boot_context, DomainRuntime, Platform};
use rhetsim_runtime::mttcg::{MttcgClock, MttcgConfig, MttcgMode, MttcgTuning, DEFAULT_SLICE};
use rhetsim_runtime::{FreeRunningLifecycle, FreeRunningScope};
use std::collections::BTreeMap;
use std::io::Write as IoWrite;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Host timebase for free-running scopes (10 MHz).
pub const FREE_RUNNING_TIMEBASE_HZ: u64 = 10_000_000;
/// Idle-slice tick budget per quantum.
pub const FREE_RUNNING_IDLE_SLICE_TICKS: u64 = FREE_RUNNING_TIMEBASE_HZ / 100;
/// Batch jump for idle hart rounds.
pub const FREE_RUNNING_IDLE_BATCH_JUMP: u64 = FREE_RUNNING_TIMEBASE_HZ;
/// Idle horizon before a hart parks.
pub const FREE_RUNNING_IDLE_HORIZON_TICKS: u64 = 3600 * FREE_RUNNING_TIMEBASE_HZ;
/// Idle batch rounds per horizon.
pub const FREE_RUNNING_IDLE_BATCH_ROUNDS: u64 = 10_000;
const GENERIC_MAX_STEPS: u64 = 100_000_000;

/// Default idle/init tuning for free-running scopes; callers override
/// `init_marker`/`early_stop_on_init` for their boot contract.
pub fn default_free_running_tuning() -> MttcgTuning {
    MttcgTuning {
        timebase_hz: FREE_RUNNING_TIMEBASE_HZ,
        idle_slice_ticks: FREE_RUNNING_IDLE_SLICE_TICKS,
        idle_batch_jump: FREE_RUNNING_IDLE_BATCH_JUMP,
        idle_horizon_ticks: FREE_RUNNING_IDLE_HORIZON_TICKS,
        idle_batch_rounds: FREE_RUNNING_IDLE_BATCH_ROUNDS,
        init_marker: Vec::new(),
        early_stop_on_init: false,
    }
}

/// Kind of composite boundary plumbing units that boundary state management
/// resets itself; scope lifecycles skip them.
const BOUNDARY_VIEW_KIND: &str = "rhetsim-boundary-channel-view";

struct PlatformGroupInner {
    providers: Vec<Arc<dyn IrqProvider>>,
    timers: Vec<Arc<dyn TimerSource>>,
    fallback_clock: Arc<AtomicU64>,
    hooks: Mutex<Vec<Option<WakeHook>>>,
}

/// Shared wake/resource group for one or more free-running scopes that use
/// the same device set (shared-device execution domains).
///
/// Each scope gets its own [`MttcgPlatform`] view so the engine slice budget
/// and console drain stay per-scope, while timer/interrupt providers are
/// shared and every device wake fans out to all active scope hubs.
#[derive(Clone)]
pub struct FreeRunningPlatformGroup {
    inner: Arc<PlatformGroupInner>,
}

impl FreeRunningPlatformGroup {
    /// Create a group over the shared providers and optional wake console.
    pub fn new(
        providers: Vec<Arc<dyn IrqProvider>>,
        timers: Vec<Arc<dyn TimerSource>>,
        wake_console: Option<Arc<dyn ConsoleIo>>,
    ) -> Self {
        let inner = Arc::new(PlatformGroupInner {
            providers,
            timers,
            fallback_clock: Arc::new(AtomicU64::new(0)),
            hooks: Mutex::new(Vec::new()),
        });
        let hooks = {
            let inner = Arc::clone(&inner);
            Arc::new(move || {
                let active: Vec<WakeHook> = inner
                    .hooks
                    .lock_or_recover()
                    .iter()
                    .flatten()
                    .cloned()
                    .collect();
                for hook in active {
                    hook();
                }
            }) as WakeHook
        };
        for provider in &inner.providers {
            provider.set_wake_hook(Some(Arc::clone(&hooks)));
        }
        if let Some(console) = wake_console {
            console.set_wake_hook(Some(hooks));
        }
        Self { inner }
    }

    /// Create a per-scope platform view. `tick_divisor` scales provider
    /// ticks so aggregate/div clock semantics stay consistent across scopes
    /// sharing one timer.
    pub fn platform(
        &self,
        num_harts: usize,
        tick_divisor: u64,
        console: Option<Arc<dyn ConsoleIo>>,
        allow_idle_advance: bool,
    ) -> Arc<dyn MttcgPlatform> {
        let slot = {
            let mut hooks = self.inner.hooks.lock_or_recover();
            hooks.push(None);
            hooks.len() - 1
        };
        Arc::new(DomainMttcgPlatform {
            num_harts,
            tick_divisor: tick_divisor.max(1),
            console,
            group: Arc::clone(&self.inner),
            slot,
            allow_idle_advance,
        })
    }
}

struct DomainMttcgPlatform {
    num_harts: usize,
    tick_divisor: u64,
    console: Option<Arc<dyn ConsoleIo>>,
    group: Arc<PlatformGroupInner>,
    slot: usize,
    allow_idle_advance: bool,
}

/// Build the shared MTTCG platform view from foundation contracts.
///
/// Both the generic free-running scope builder and the boot adapter use this
/// single implementation; providers supply timer/interrupt state and the
/// console supplies buffered UART output.
pub fn free_running_platform(
    num_harts: usize,
    providers: Vec<Arc<dyn IrqProvider>>,
    timers: Vec<Arc<dyn TimerSource>>,
    console: Option<Arc<dyn ConsoleIo>>,
) -> Arc<dyn MttcgPlatform> {
    let group = FreeRunningPlatformGroup::new(providers, timers, console.clone());
    group.platform(num_harts, 1, console, true)
}

impl MttcgPlatform for DomainMttcgPlatform {
    fn num_harts(&self) -> usize {
        self.num_harts
    }

    fn shared_clock(&self) -> Arc<AtomicU64> {
        self.group
            .timers
            .iter()
            .find_map(|timer| timer.shared_clock())
            .unwrap_or_else(|| Arc::clone(&self.group.fallback_clock))
    }

    fn mtime(&self) -> u64 {
        self.group
            .timers
            .iter()
            .map(|timer| timer.time_ticks())
            .max()
            .unwrap_or_else(|| self.shared_clock().load(Ordering::Acquire))
    }

    fn tick(&self, steps: u64) {
        let delta = steps / self.tick_divisor;
        if delta == 0 {
            return;
        }
        for timer in &self.group.timers {
            timer.tick(delta);
        }
    }

    fn set_wake_hook(&self, hook: Option<WakeHook>) {
        let mut hooks = self.group.hooks.lock_or_recover();
        if let Some(slot) = hooks.get_mut(self.slot) {
            *slot = hook;
        }
    }

    fn set_smp_claim(&self, enabled: bool) {
        for provider in &self.group.providers {
            provider.set_smp_claim(enabled);
        }
    }

    fn take_uart_output(&self) -> Vec<u8> {
        self.console
            .as_ref()
            .map(|console| console.take_output())
            .unwrap_or_default()
    }

    fn hart_timer_deadline(&self, hart: usize, horizon: u64) -> u64 {
        self.group
            .timers
            .iter()
            .find_map(|timer| timer.hart_deadline(hart as u32, horizon))
            .unwrap_or(u64::MAX)
    }

    fn idle_advance_allowed(&self) -> bool {
        self.allow_idle_advance
    }
}

/// The first console-capable unit in `preferred` declaration order followed
/// by the domain's remaining unit ids.
pub fn discover_console(
    domain: &DomainRuntime,
    preferred: &[UnitId],
) -> Option<Arc<dyn ConsoleIo>> {
    let mut ids: Vec<UnitId> = preferred.to_vec();
    for id in domain.units.all_ids() {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        if let Some(console) = guard.console_io() {
            return Some(console);
        }
    }
    None
}

/// The first unit-owned console writer in the domain (adapter-owned inner
/// UART logs); boot paths usually supply their own sink instead.
pub fn discover_console_writer(domain: &DomainRuntime) -> Option<Box<dyn IoWrite + Send>> {
    for id in domain.units.all_ids() {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        if let Some(writer) = guard.console_writer() {
            return Some(writer);
        }
    }
    None
}

/// Configuration for one assembled free-running scope.
pub struct FreeRunningSpec {
    /// Shared timer/interrupt/console device view.
    pub platform: Arc<dyn MttcgPlatform>,
    /// MTTCG engine configuration.
    pub config: MttcgConfig,
    /// Effective MTTCG mode.
    pub mode: MttcgMode,
    /// Idle/init tuning constants.
    pub tuning: MttcgTuning,
    /// Stop flag shared with the guest finisher and the console.
    pub stop: Arc<AtomicBool>,
    /// Instruction budget for the whole run (0 = unlimited).
    pub max_steps: u64,
    /// Interactive console mode.
    pub interactive: bool,
    /// Console output sink.
    pub console_out: Option<Box<dyn IoWrite + Send>>,
    /// Host input poll hook (keyboard/stdin).
    pub poll_io: Option<Box<dyn Fn() + Send + Sync>>,
    /// Device poll hook (net/child slots).
    pub device_poll: Option<Box<dyn Fn() + Send + Sync>>,
    /// Next device event deadline in ticks, if any.
    pub device_next_event: Option<Box<dyn Fn() -> Option<u64> + Send + Sync>>,
    /// Optional timeline handle for MTTCG events.
    pub timeline: Option<TimelineHandle>,
    /// Hart index offset for scopes sharing one platform group.
    pub hart_base: usize,
}

/// Consume executable units into one free-running scope through the
/// foundation `Unit::into_mttcg_hart` contract.
///
/// This is the single hart-assembly point for both execution paths; callers
/// apply concrete CPU configuration before handing the units over.
pub fn build_free_running_scope(
    spec: FreeRunningSpec,
    units: Vec<Box<dyn Unit>>,
) -> Result<FreeRunningScope, String> {
    let mut harts: Vec<Box<dyn MttcgHart>> = Vec::with_capacity(units.len());
    for (index, unit) in units.into_iter().enumerate() {
        let id = unit.id().clone();
        harts.push(
            unit.into_mttcg_hart(spec.hart_base + index, Arc::clone(&spec.platform))
                .ok_or_else(|| {
                    format!(
                        "executable unit '{}' does not support MTTCG execution",
                        id.as_str()
                    )
                })?,
        );
    }
    Ok(FreeRunningScope {
        harts,
        platform: spec.platform,
        config: spec.config,
        mode: spec.mode,
        tuning: spec.tuning,
        stop: spec.stop,
        max_steps: spec.max_steps,
        interactive: spec.interactive,
        console_out: spec.console_out,
        all_output: Vec::new(),
        poll_io: spec.poll_io,
        device_poll: spec.device_poll,
        device_next_event: spec.device_next_event,
        timeline: spec.timeline,
        fence_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        last_stats: None,
    })
}

/// Boot-context source for a scope lifecycle: cold boots re-prepare the
/// context so reboot paths can reload assets from disk.
pub type BootContextProvider = Box<dyn Fn() -> Result<Option<BootContext>, String> + Send + Sync>;

struct DomainScopeLifecycle {
    units: Vec<UnitArc>,
    host_memories: Vec<Arc<dyn rhetsim_core::host::HostMemory>>,
    boot: BootContextProvider,
}

impl DomainScopeLifecycle {
    fn discard(&self, harts: &mut Vec<Box<dyn MttcgHart>>) -> Result<(), String> {
        for unit in &self.units {
            let mut guard = unit.lock_or_recover();
            if guard.kind() == BOUNDARY_VIEW_KIND {
                // Boundary channel views are boundary-owned plumbing; the
                // boundary state machine resets them itself.
                continue;
            }
            guard.reset().map_err(|error| error.to_string())?;
        }
        for memory in &self.host_memories {
            memory.clear().map_err(|error| error.to_string())?;
        }
        for hart in harts.iter_mut() {
            hart.reset_state()?;
        }
        Ok(())
    }
}

impl FreeRunningLifecycle for DomainScopeLifecycle {
    fn power_off(&self, harts: &mut Vec<Box<dyn MttcgHart>>) -> Result<(), String> {
        self.discard(harts)
    }

    fn cold_boot(&self, harts: &mut Vec<Box<dyn MttcgHart>>) -> Result<(), String> {
        self.discard(harts)?;
        let boot = (self.boot)()?;
        if let Some(boot) = boot {
            for hart in harts.iter_mut() {
                hart.reload_boot(&boot)?;
            }
        }
        Ok(())
    }
}

/// Build the shared power lifecycle for a free-running scope: power-off
/// discards device/memory/hart state, cold boots re-prepare the boot context
/// through the provider and reload every hart.
pub fn build_domain_lifecycle(
    units: Vec<UnitArc>,
    host_memories: Vec<Arc<dyn rhetsim_core::host::HostMemory>>,
    boot: impl Fn() -> Result<Option<BootContext>, String> + Send + Sync + 'static,
) -> Arc<dyn FreeRunningLifecycle> {
    Arc::new(DomainScopeLifecycle {
        units,
        host_memories,
        boot: Box::new(boot),
    })
}

/// Free-running scope specs keyed by scheduler scope.
pub(crate) type DomainScopeSpecs = Vec<(ScopeId, FreeRunningScope)>;
/// Power lifecycle hooks keyed by scheduler scope.
pub(crate) type DomainScopeLifecycles = BTreeMap<ScopeId, Arc<dyn FreeRunningLifecycle>>;

/// Assemble free-running scopes for every `FreeRunning` domain scope that owns
/// executable units.
pub(crate) fn build_domain_scopes(
    platform: &mut Platform,
    catalog: &Arc<ComponentCatalog>,
    manifest_dir: &Path,
    timeline: Option<TimelineHandle>,
) -> Result<(DomainScopeSpecs, DomainScopeLifecycles), String> {
    let expanded = platform.expanded.clone();
    let plans = expanded.domain_plan().map_err(|error| error.to_string())?;
    let mut specs = Vec::new();
    let mut lifecycles: BTreeMap<ScopeId, Arc<dyn FreeRunningLifecycle>> = BTreeMap::new();

    for plan in &plans {
        let Some(domain_index) = platform
            .domains
            .iter()
            .position(|domain| domain.path == plan.path)
        else {
            continue;
        };
        let scope_id = platform.domains[domain_index].execution.scope;
        let Some(scope_id) = scope_id else {
            continue;
        };
        let mode = platform.scope(scope_id).map(|scope| scope.mode());
        if mode != Some(ExecutionScopeKind::FreeRunning) {
            continue;
        }
        let executable_ids: Vec<UnitId> = plan
            .domain
            .units
            .iter()
            .filter(|unit| {
                catalog
                    .get(&unit.kind)
                    .is_some_and(|class| class.caps.contains(UnitCaps::EXECUTABLE))
            })
            .map(|unit| plan.path.qualify(&unit.id))
            .collect();
        if executable_ids.is_empty() {
            continue;
        }
        let boot = if plan.path.is_root() {
            expanded.root_boot()
        } else {
            plan.domain.boot.as_ref()
        };
        let boot_ctx = match boot {
            Some(boot) if !boot.is_empty() => {
                let view = rhetsim_manifest::DomainView::at(&expanded, &plan.path)
                    .map_err(|error| error.to_string())?;
                let (dram_base, _) = rhetsim_manifest::domain_dram(&view, catalog);
                Some(
                    prepare_boot_context(
                        &expanded,
                        &plan.path,
                        boot,
                        manifest_dir,
                        dram_base,
                        &[],
                        catalog,
                        None,
                    )
                    .map_err(|error| error.to_string())?,
                )
            }
            _ => None,
        };

        let domain: &mut DomainRuntime = &mut platform.domains[domain_index];
        let mut providers = domain.shared_providers.clone();
        let mut timers: Vec<Arc<dyn TimerSource>> = Vec::new();
        let mut console = None;
        let mut reset_units: Vec<UnitArc> = Vec::new();
        let all_ids = domain.units.all_ids();
        for id in all_ids {
            let Some(unit) = domain.units.get(&id) else {
                continue;
            };
            let guard = unit.lock_or_recover();
            if guard.caps().contains(UnitCaps::EXECUTABLE) {
                continue;
            }
            reset_units.push(Arc::clone(&unit));
            if let Some(provider) = guard.as_irq_provider() {
                providers.push(provider);
            }
            if let Some(timer) = guard.as_timer_source() {
                timers.push(timer);
            }
            if console.is_none() {
                console = guard.console_io();
            }
        }
        let writer = discover_console_writer(domain);
        let host_memories: Vec<Arc<dyn rhetsim_core::host::HostMemory>> =
            domain.host_memory.values().cloned().collect();
        let num_harts = executable_ids.len();
        let platform_impl = free_running_platform(num_harts, providers, timers, console);
        let mut units: Vec<Box<dyn Unit>> = Vec::with_capacity(num_harts);
        for id in &executable_ids {
            let unit = domain.units.take(id).ok_or_else(|| {
                format!(
                    "free-running unit '{}' could not be consumed from domain '{}'",
                    id,
                    plan.path.as_str()
                )
            })?;
            units.push(unit);
        }
        let scope = build_free_running_scope(
            FreeRunningSpec {
                platform: platform_impl,
                config: MttcgConfig {
                    enabled: true,
                    mode: Some(MttcgMode::Safe),
                    clock: MttcgClock::Div,
                    slice: DEFAULT_SLICE,
                },
                mode: MttcgMode::Safe,
                tuning: default_free_running_tuning(),
                stop: Arc::new(AtomicBool::new(false)),
                max_steps: GENERIC_MAX_STEPS,
                interactive: false,
                console_out: writer,
                poll_io: None,
                device_poll: None,
                device_next_event: None,
                timeline: timeline.clone(),
                hart_base: 0,
            },
            units,
        )?;
        let boot_for_lifecycle = boot_ctx.clone();
        let lifecycle = build_domain_lifecycle(reset_units, host_memories, move || {
            Ok(boot_for_lifecycle.clone())
        });
        lifecycles.insert(scope_id, lifecycle);
        specs.push((scope_id, scope));
    }
    Ok((specs, lifecycles))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::error::OmniResult;
    use std::sync::atomic::AtomicUsize;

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
}
