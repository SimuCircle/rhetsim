//! Build Scheduler free-running scopes for realized domains.
//!
//! Components expose free-running support through foundation contracts
//! (`MttcgHartCapability`, `IrqProvider`/`TimerSource`, `ConsoleIo`), so the control
//! plane can assemble a scope without depending on concrete component crates.
//!
//! This module is the single scope/lifecycle builder for both execution
//! paths: the generic control flow (via [`build_domain_scopes`]) and the CLI
//! boot adapter (via [`build_free_running_scope`] + [`build_domain_lifecycle`]).
//! Host-driven CPU configuration (JIT switch, DRAM direct mapping, boot
//! handoff) stays in the entry adapter through `MachineCoreControlCapability`;
//! the builder receives plain `Box<dyn Unit>` values.

use crate::execute::UnitArc;
use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_core::boot::BootContext;
use rhetsim_core::host::{ConsoleIo, HostMemory, ShutdownSink};
use rhetsim_core::irq::{IrqProvider, TimerSource};
use rhetsim_core::qos::TimedQosAdapter;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{MachineCoreControlCapability, Unit, UnitCaps, UnitId};
use rhetsim_core::wake::WakeHook;
use rhetsim_kit::behavior::class_has_role;
use rhetsim_kit::{ComponentCatalog, ComponentRole, DomainPath, ExecutionScopeKind, ScopeId};
use rhetsim_realizer::{prepare_boot_context, BootContextRequest, DomainRuntime, Platform};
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotActivity {
    Inactive,
    Running,
    Parked,
}

struct GroupSlot {
    hook: Option<WakeHook>,
    smp_claim: bool,
    activity: SlotActivity,
}

impl GroupSlot {
    fn new() -> Self {
        Self {
            hook: None,
            smp_claim: false,
            activity: SlotActivity::Inactive,
        }
    }
}

struct PlatformGroupInner {
    providers: Vec<Arc<dyn IrqProvider>>,
    timers: Vec<Arc<dyn TimerSource>>,
    fallback_clock: Arc<AtomicU64>,
    /// Serializes group activity transitions with idle clock advancement.
    idle_gate: Mutex<()>,
    slots: Mutex<Vec<GroupSlot>>,
    /// Set by the CLI boot adapter when a single-hart scope exclusively owns
    /// its DRAM backing and may keep direct fast-TLB access armed.
    direct_memory_allowed: AtomicBool,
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
            idle_gate: Mutex::new(()),
            slots: Mutex::new(Vec::new()),
            direct_memory_allowed: AtomicBool::new(false),
        });
        let hooks = {
            let inner = Arc::clone(&inner);
            Arc::new(move || {
                let active: Vec<WakeHook> = inner
                    .slots
                    .lock_or_recover()
                    .iter()
                    .filter_map(|slot| slot.hook.clone())
                    .collect();
                for hook in active {
                    hook();
                }
            }) as WakeHook
        };
        for provider in &inner.providers {
            provider.set_wake_hook(Some(Arc::clone(&hooks)));
        }
        for timer in &inner.timers {
            timer.set_wake_hook(Some(Arc::clone(&hooks)));
        }
        if let Some(console) = wake_console {
            console.set_wake_hook(Some(hooks));
        }
        Self { inner }
    }

    /// Allow (or forbid) the single-hart direct-memory fast-TLB lease for
    /// scopes created from this group.
    pub fn set_direct_memory_allowed(&self, allowed: bool) {
        self.inner
            .direct_memory_allowed
            .store(allowed, Ordering::Release);
    }

    /// Create a per-scope platform view. Each scope owns its clock
    /// fractional remainder and hook slot while sharing the underlying
    /// providers and timers with the group.
    pub fn platform(
        &self,
        num_harts: usize,
        console: Option<Arc<dyn ConsoleIo>>,
        allow_idle_advance: bool,
    ) -> Arc<dyn MttcgPlatform> {
        let slot = {
            let mut slots = self.inner.slots.lock_or_recover();
            slots.push(GroupSlot::new());
            slots.len() - 1
        };
        Arc::new(DomainMttcgPlatform {
            num_harts,
            console,
            group: Arc::clone(&self.inner),
            slot,
            allow_idle_advance,
            div_remainder: Mutex::new(0),
        })
    }
}

/// Arm the single-hart direct-memory fast-TLB lease when eligible and build
/// the root free-running platform (or a view over an existing shared group).
///
/// `blocked` carries the caller's structural disqualifiers (child domains,
/// timed units, host poll/DMA hooks, QoS fabric, disabled JIT or MTTCG
/// shared-monitor mode). The `RHETSIM_FAST_TLB` environment switch can opt
/// out of the lease without changing the platform shape.
pub fn prepare_root_platform(
    cpus: &mut [Box<dyn Unit>],
    dram_host: &dyn HostMemory,
    shared_group: Option<&FreeRunningPlatformGroup>,
    providers: Vec<Arc<dyn IrqProvider>>,
    timers: Vec<Arc<dyn TimerSource>>,
    uart: Arc<dyn ConsoleIo>,
    blocked: bool,
) -> Arc<dyn MttcgPlatform> {
    if let Some(group) = shared_group {
        return group.platform(cpus.len(), Some(uart), false);
    }
    let fast_tlb_requested = std::env::var_os("RHETSIM_FAST_TLB").is_none_or(|value| {
        let text = value.to_string_lossy();
        !text.is_empty() && text != "0" && !text.eq_ignore_ascii_case("false")
    });
    let mut direct_wired = false;
    if !blocked && cpus.len() == 1 && fast_tlb_requested {
        if let Some(direct) = dram_host.enable_mttcg_raw() {
            for unit in cpus.iter_mut() {
                if let Some(control) = unit.capability_mut::<MachineCoreControlCapability>() {
                    control.set_direct_memory(direct.ptr(), direct.base(), direct.size());
                    direct_wired = true;
                }
            }
        }
    }
    let group = FreeRunningPlatformGroup::new(providers, timers, Some(Arc::clone(&uart)));
    group.set_direct_memory_allowed(direct_wired);
    group.platform(cpus.len(), Some(uart), true)
}

struct DomainMttcgPlatform {
    num_harts: usize,
    console: Option<Arc<dyn ConsoleIo>>,
    group: Arc<PlatformGroupInner>,
    slot: usize,
    allow_idle_advance: bool,
    /// Fractional instruction count retained between `Div` clock updates so
    /// short slices do not lose ticks to integer truncation.
    div_remainder: Mutex<u64>,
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
    group.platform(num_harts, console, true)
}

impl DomainMttcgPlatform {
    fn advance_timer(&self, delta: u64) {
        if delta == 0 {
            return;
        }
        if self.group.timers.is_empty() {
            // Without a timer source the fallback shared clock is the only
            // work-driven time axis (used by device/QoS deadlines).
            self.group
                .fallback_clock
                .fetch_add(delta, Ordering::Release);
            return;
        }
        for timer in &self.group.timers {
            timer.tick(delta);
        }
    }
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
        self.advance_timer(steps);
    }

    fn tick_div(&self, steps: u64, active_harts: u64) {
        let active = active_harts.max(1);
        let delta = {
            let mut remainder = self.div_remainder.lock_or_recover();
            let total = remainder.saturating_add(steps);
            let delta = total / active;
            *remainder = total % active;
            delta
        };
        if delta > 0 {
            self.advance_timer(delta);
        }
    }

    fn set_wake_hook(&self, hook: Option<WakeHook>) {
        let mut slots = self.group.slots.lock_or_recover();
        if let Some(slot) = slots.get_mut(self.slot) {
            slot.hook = hook;
        }
    }

    fn set_smp_claim(&self, enabled: bool) {
        let any_claim = {
            let mut slots = self.group.slots.lock_or_recover();
            if let Some(slot) = slots.get_mut(self.slot) {
                slot.smp_claim = enabled;
            }
            slots.iter().any(|slot| slot.smp_claim)
        };
        for provider in &self.group.providers {
            provider.set_smp_claim(any_claim);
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

    fn hart_supervisor_timer_deadline(&self, hart: usize, horizon: u64) -> u64 {
        self.group
            .timers
            .iter()
            .find_map(|timer| timer.hart_supervisor_deadline(hart as u32, horizon))
            .unwrap_or(u64::MAX)
    }

    fn idle_advance_allowed(&self) -> bool {
        if !self.allow_idle_advance {
            return false;
        }
        let slots = self.group.slots.lock_or_recover();
        if slots
            .iter()
            .any(|slot| slot.activity == SlotActivity::Running)
        {
            return false;
        }
        let leader = slots
            .iter()
            .position(|slot| slot.activity == SlotActivity::Parked);
        leader == Some(self.slot)
    }

    fn try_advance_idle_clock(&self, advance: u64) -> bool {
        if !self.allow_idle_advance {
            return false;
        }
        let _gate = self.group.idle_gate.lock_or_recover();
        {
            let slots = self.group.slots.lock_or_recover();
            if slots
                .iter()
                .any(|slot| slot.activity == SlotActivity::Running)
            {
                return false;
            }
            let leader = slots
                .iter()
                .position(|slot| slot.activity == SlotActivity::Parked);
            if leader != Some(self.slot) {
                return false;
            }
        }
        self.advance_timer(advance);
        true
    }

    fn enter_scope_slice(&self) {
        self.set_activity(SlotActivity::Running);
    }

    fn set_all_harts_parked(&self, all_parked: bool) {
        self.set_activity(if all_parked {
            SlotActivity::Parked
        } else {
            SlotActivity::Running
        });
    }

    fn leave_scope_slice(&self) {
        self.set_activity(SlotActivity::Inactive);
    }

    fn direct_memory_allowed(&self) -> bool {
        self.group.direct_memory_allowed.load(Ordering::Acquire)
    }
}

impl DomainMttcgPlatform {
    fn set_activity(&self, activity: SlotActivity) {
        let _gate = self.group.idle_gate.lock_or_recover();
        let mut slots = self.group.slots.lock_or_recover();
        if let Some(slot) = slots.get_mut(self.slot) {
            slot.activity = activity;
        }
    }
}

/// Declared unit ids of one domain in manifest order, qualified with the
/// domain path (empty when the view cannot be resolved).
fn declared_unit_ids(
    expanded: &rhetsim_manifest::ExpandedManifest,
    path: &DomainPath,
) -> Vec<UnitId> {
    rhetsim_manifest::DomainView::at(expanded, path)
        .map(|view| {
            view.units()
                .iter()
                .map(|unit| path.qualify(&unit.id))
                .collect()
        })
        .unwrap_or_default()
}

/// The first console-capable unit in `preferred` declaration order followed
/// by the domain's remaining unit ids.
///
/// When `catalog` is provided, only classes declaring
/// [`ComponentRole::Console`] are considered; capability (`console_io`) and
/// role metadata must agree.
pub fn discover_console(
    domain: &DomainRuntime,
    preferred: &[UnitId],
    catalog: Option<&ComponentCatalog>,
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
        if let Some(catalog) = catalog {
            if !class_has_role(Some(catalog), guard.kind(), ComponentRole::Console) {
                continue;
            }
        }
        if let Some(console) = guard.capability_owned::<rhetsim_kit::unit::ConsoleIoCapability>() {
            return Some(console);
        }
    }
    None
}

/// The first console-capable unit across a realized platform's domains in
/// declaration order.
pub fn discover_platform_console(
    platform: &Platform,
    catalog: Option<&ComponentCatalog>,
) -> Option<Arc<dyn ConsoleIo>> {
    for domain in &platform.domains {
        let preferred = declared_unit_ids(&platform.expanded, &domain.path);
        if let Some(console) = discover_console(domain, &preferred, catalog) {
            return Some(console);
        }
    }
    None
}

/// Shutdown sinks exposed by a domain's units in `preferred` declaration
/// order followed by the domain's remaining unit ids.
///
/// When `catalog` is provided, only classes declaring
/// [`ComponentRole::ShutdownSink`] are considered.
pub fn discover_shutdown_sinks(
    domain: &DomainRuntime,
    preferred: &[UnitId],
    catalog: Option<&ComponentCatalog>,
) -> Vec<Arc<dyn ShutdownSink>> {
    let mut ids: Vec<UnitId> = preferred.to_vec();
    for id in domain.units.all_ids() {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut sinks = Vec::new();
    for id in ids {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        if let Some(catalog) = catalog {
            if !class_has_role(Some(catalog), guard.kind(), ComponentRole::ShutdownSink) {
                continue;
            }
        }
        if let Some(sink) = guard.capability_owned::<rhetsim_kit::unit::ShutdownSinkCapability>() {
            sinks.push(sink);
        }
    }
    sinks
}

/// Snapshot every domain's shutdown sinks before execution units are consumed
/// by free-running scopes or boot adapters.
pub fn collect_platform_exit_sinks(
    platform: &Platform,
    catalog: Option<&ComponentCatalog>,
) -> Vec<(DomainPath, Vec<Arc<dyn ShutdownSink>>)> {
    platform
        .domains
        .iter()
        .filter_map(|domain| {
            let preferred = declared_unit_ids(&platform.expanded, &domain.path);
            let sinks = discover_shutdown_sinks(domain, &preferred, catalog);
            (!sinks.is_empty()).then(|| (domain.path.clone(), sinks))
        })
        .collect()
}

/// The first unit-owned console writer in the domain (adapter-owned inner
/// UART logs); boot paths usually supply their own sink instead.
pub fn discover_console_writer(domain: &DomainRuntime) -> Option<Box<dyn IoWrite + Send>> {
    for id in domain.units.all_ids() {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        if let Some(writer) = guard.capability_owned::<rhetsim_kit::unit::ConsoleWriterCapability>()
        {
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
/// foundation `MttcgHartCapability` contract.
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
            unit.into_capability::<rhetsim_core::unit::MttcgHartCapability>((
                spec.hart_base + index,
                Arc::clone(&spec.platform),
            ))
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
            if !guard.reset_on_domain_lifecycle() {
                // Boundary-owned plumbing is reset by the boundary state machine.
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

fn push_unique<T: ?Sized>(list: &mut Vec<Arc<T>>, item: Arc<T>) {
    if !list.iter().any(|existing| Arc::ptr_eq(existing, &item)) {
        list.push(item);
    }
}

struct GroupMaterials {
    providers: Vec<Arc<dyn IrqProvider>>,
    timers: Vec<Arc<dyn TimerSource>>,
    console: Option<Arc<dyn ConsoleIo>>,
}

fn collect_group_materials(
    platform: &Platform,
    domain_index: usize,
    expanded: &rhetsim_manifest::ExpandedManifest,
    catalog: &ComponentCatalog,
) -> GroupMaterials {
    let domain = &platform.domains[domain_index];
    let mut providers = domain.shared_providers.clone();
    let mut timers = domain.shared_timers.clone();
    for id in domain.units.all_ids() {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        if UnitCaps::of(&**guard).contains(UnitCaps::EXECUTABLE) {
            continue;
        }
        if let Some(provider) = guard.capability_owned::<rhetsim_kit::unit::IrqProviderCapability>()
        {
            push_unique(&mut providers, provider);
        }
        if let Some(timer) = guard.capability_owned::<rhetsim_kit::unit::TimerSourceCapability>() {
            push_unique(&mut timers, timer);
        }
    }
    let preferred = declared_unit_ids(expanded, &domain.path);
    let console = discover_console(domain, &preferred, Some(catalog));
    GroupMaterials {
        providers,
        timers,
        console,
    }
}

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
    let mut groups: BTreeMap<DomainPath, FreeRunningPlatformGroup> = BTreeMap::new();
    let mut qos_by_domain: BTreeMap<DomainPath, Vec<Arc<TimedQosAdapter>>> = BTreeMap::new();
    for boundary in platform.boundaries() {
        let Some(adapter) = boundary.qos_ops().and_then(|ops| ops.timed_qos()) else {
            continue;
        };
        let owner = boundary
            .sides()
            .iter()
            .map(|side| side.domain.clone())
            .find(|path| {
                platform
                    .domain(path)
                    .and_then(|domain| domain.execution.mode)
                    .is_some()
            })
            .unwrap_or_else(|| boundary.sides()[0].domain.clone());
        qos_by_domain.entry(owner).or_default().push(adapter);
    }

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
                let (dram_base, _) = rhetsim_realizer::domain_dram(&view, catalog);
                Some(
                    prepare_boot_context(BootContextRequest {
                        expanded: &expanded,
                        path: &plan.path,
                        boot,
                        manifest_dir,
                        dram_base,
                        boundary_nodes: &[],
                        catalog,
                        memory_override: None,
                    })
                    .map_err(|error| error.to_string())?,
                )
            }
            _ => None,
        };

        let preferred_console = declared_unit_ids(&expanded, &plan.path);
        let owner_path = platform.domains[domain_index]
            .shared_devices
            .as_ref()
            .map(|binding| binding.provider.clone())
            .unwrap_or_else(|| plan.path.clone());
        let group = if let Some(group) = groups.get(&owner_path) {
            group.clone()
        } else {
            let owner_index = if owner_path == plan.path {
                domain_index
            } else {
                platform
                    .domains
                    .iter()
                    .position(|domain| domain.path == owner_path)
                    .ok_or_else(|| {
                        format!(
                            "shared-device provider '{}' for domain '{}' is not realized",
                            owner_path.as_str(),
                            plan.path.as_str()
                        )
                    })?
            };
            let materials =
                collect_group_materials(platform, owner_index, &expanded, catalog.as_ref());
            let group = FreeRunningPlatformGroup::new(
                materials.providers,
                materials.timers,
                materials.console,
            );
            groups.insert(owner_path, group.clone());
            group
        };
        let domain: &mut DomainRuntime = &mut platform.domains[domain_index];
        let mut reset_units: Vec<UnitArc> = Vec::new();
        let all_ids = domain.units.all_ids();
        for id in all_ids {
            let Some(unit) = domain.units.get(&id) else {
                continue;
            };
            let guard = unit.lock_or_recover();
            if UnitCaps::of(&**guard).contains(UnitCaps::EXECUTABLE) {
                continue;
            }
            reset_units.push(Arc::clone(&unit));
        }
        let console = discover_console(domain, &preferred_console, Some(catalog.as_ref()));
        let writer = discover_console_writer(domain);
        let host_memories: Vec<Arc<dyn rhetsim_core::host::HostMemory>> =
            domain.host_memory.values().cloned().collect();
        let num_harts = executable_ids.len();
        let platform_impl = group.platform(num_harts, console, true);
        let ns_per_tick = 1_000_000_000 / FREE_RUNNING_TIMEBASE_HZ;
        let qos_clock = crate::qos_timing::FabricQosClock::new(
            qos_by_domain.remove(&plan.path).unwrap_or_default(),
            timeline.clone(),
        )
        .map_err(|error| error.to_string())?
        .map(Arc::new);
        let qos_poll = qos_clock.as_ref().map(|clock| {
            let clock = Arc::clone(clock);
            let platform_clock = Arc::clone(&platform_impl);
            Box::new(move || {
                let now_ns = platform_clock.mtime().saturating_mul(ns_per_tick);
                let _ = clock.advance_to_ns(now_ns);
            }) as Box<dyn Fn() + Send + Sync>
        });
        let qos_next_event = qos_clock.as_ref().map(|clock| {
            let clock = Arc::clone(clock);
            Box::new(move || clock.next_event_ns().map(|ns| ns.div_ceil(ns_per_tick)))
                as Box<dyn Fn() -> Option<u64> + Send + Sync>
        });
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
                device_poll: qos_poll,
                device_next_event: qos_next_event,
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
