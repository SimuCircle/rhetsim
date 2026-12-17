//! Build Scheduler free-running scopes for realized domains.
//!
//! Components expose free-running support through foundation contracts
//! (`Unit::into_mttcg_hart`, `HartIrqProvider`, `ConsoleIo`), so the control
//! plane can assemble a scope without depending on concrete component crates.

use crate::execute::UnitArc;
use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_core::host::ConsoleIo;
use rhetsim_core::irq::HartIrqProvider;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{UnitCaps, UnitId};
use rhetsim_core::wake::WakeHook;
use rhetsim_kit::{ComponentCatalog, ExecutionScopeKind, ScopeId};
use rhetsim_realizer::{prepare_boot_context, DomainRuntime, Platform};
use rhetsim_runtime::mttcg::{MttcgClock, MttcgConfig, MttcgMode, MttcgTuning, DEFAULT_SLICE};
use rhetsim_runtime::{FreeRunningLifecycle, FreeRunningScope};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const INNER_TIMEBASE_HZ: u64 = 10_000_000;
const GENERIC_MAX_STEPS: u64 = 100_000_000;

struct PlatformGroupInner {
    providers: Vec<Arc<dyn HartIrqProvider>>,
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
        providers: Vec<Arc<dyn HartIrqProvider>>,
        wake_console: Option<Arc<dyn ConsoleIo>>,
    ) -> Self {
        let inner = Arc::new(PlatformGroupInner {
            providers,
            fallback_clock: Arc::new(AtomicU64::new(0)),
            hooks: Mutex::new(Vec::new()),
        });
        let hooks = {
            let inner = Arc::clone(&inner);
            Arc::new(move || {
                let active: Vec<WakeHook> = inner
                    .hooks
                    .lock()
                    .map(|slots| slots.iter().flatten().cloned().collect())
                    .unwrap_or_default();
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
            let mut hooks = self
                .inner
                .hooks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
    providers: Vec<Arc<dyn HartIrqProvider>>,
    console: Option<Arc<dyn ConsoleIo>>,
) -> Arc<dyn MttcgPlatform> {
    let group = FreeRunningPlatformGroup::new(providers, console.clone());
    group.platform(num_harts, 1, console, true)
}

impl MttcgPlatform for DomainMttcgPlatform {
    fn num_harts(&self) -> usize {
        self.num_harts
    }

    fn shared_clock(&self) -> Arc<AtomicU64> {
        self.group
            .providers
            .iter()
            .find_map(|provider| provider.shared_clock())
            .unwrap_or_else(|| Arc::clone(&self.group.fallback_clock))
    }

    fn mtime(&self) -> u64 {
        self.group
            .providers
            .iter()
            .find_map(|provider| provider.time_source())
            .map(|source| source())
            .unwrap_or_else(|| self.shared_clock().load(Ordering::Acquire))
    }

    fn tick(&self, steps: u64) {
        let delta = steps / self.tick_divisor;
        if delta == 0 {
            return;
        }
        for provider in &self.group.providers {
            provider.tick(delta);
        }
    }

    fn set_wake_hook(&self, hook: Option<WakeHook>) {
        let mut hooks = self
            .group
            .hooks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
            .providers
            .iter()
            .find_map(|provider| provider.hart_timer_deadline(hart as u32, horizon))
            .unwrap_or(u64::MAX)
    }

    fn idle_advance_allowed(&self) -> bool {
        self.allow_idle_advance
    }
}

struct DomainScopeLifecycle {
    units: Vec<UnitArc>,
    host_memories: Vec<Arc<dyn rhetsim_core::host::HostMemory>>,
    boot: Option<rhetsim_core::boot::BootContext>,
}

impl DomainScopeLifecycle {
    fn discard(&self, harts: &mut Vec<Box<dyn MttcgHart>>) -> Result<(), String> {
        for unit in &self.units {
            let mut guard = unit
                .lock()
                .map_err(|_| "unit registry mutex poisoned during power transition".to_string())?;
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
        if let Some(boot) = &self.boot {
            for hart in harts.iter_mut() {
                hart.reload_boot(boot)?;
            }
        }
        Ok(())
    }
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
                let (dram_base, _) = rhetsim_manifest::domain_dram(&view);
                Some(
                    prepare_boot_context(&expanded, &plan.path, boot, manifest_dir, dram_base, &[])
                        .map_err(|error| error.to_string())?,
                )
            }
            _ => None,
        };

        let domain: &mut DomainRuntime = &mut platform.domains[domain_index];
        let mut providers = domain.shared_providers.clone();
        let mut console = None;
        let mut writer = None;
        let mut reset_units: Vec<UnitArc> = Vec::new();
        let all_ids = domain.units.all_ids();
        for id in all_ids {
            let Some(unit) = domain.units.get(&id) else {
                continue;
            };
            let guard = unit
                .lock()
                .map_err(|_| "unit registry mutex poisoned".to_string())?;
            if guard.caps().contains(UnitCaps::EXECUTABLE) {
                continue;
            }
            reset_units.push(Arc::clone(&unit));
            if let Some(provider) = guard.as_hart_irq_provider() {
                providers.push(provider);
            }
            if console.is_none() {
                console = guard.console_io();
            }
            if writer.is_none() {
                writer = guard.console_writer();
            }
        }
        let host_memories: Vec<Arc<dyn rhetsim_core::host::HostMemory>> =
            domain.host_memory.values().cloned().collect();
        let num_harts = executable_ids.len();
        let platform_impl = free_running_platform(num_harts, providers, console);
        let mut harts: Vec<Box<dyn MttcgHart>> = Vec::with_capacity(num_harts);
        for (hart, id) in executable_ids.iter().enumerate() {
            let unit = domain.units.take(id).ok_or_else(|| {
                format!(
                    "free-running unit '{}' could not be consumed from domain '{}'",
                    id,
                    plan.path.as_str()
                )
            })?;
            let adapter = unit
                .into_mttcg_hart(hart, Arc::clone(&platform_impl))
                .ok_or_else(|| {
                    format!(
                        "free-running unit '{}' does not support MTTCG execution",
                        id
                    )
                })?;
            harts.push(adapter);
        }
        let scope = FreeRunningScope {
            harts,
            platform: platform_impl,
            config: MttcgConfig {
                enabled: true,
                mode: Some(MttcgMode::Safe),
                clock: MttcgClock::Div,
                slice: DEFAULT_SLICE,
            },
            mode: MttcgMode::Safe,
            tuning: MttcgTuning {
                timebase_hz: INNER_TIMEBASE_HZ,
                idle_slice_ticks: INNER_TIMEBASE_HZ / 100,
                idle_batch_jump: INNER_TIMEBASE_HZ,
                idle_horizon_ticks: 3600 * INNER_TIMEBASE_HZ,
                idle_batch_rounds: 10_000,
                init_marker: Vec::new(),
                early_stop_on_init: false,
            },
            stop: Arc::new(AtomicBool::new(false)),
            max_steps: GENERIC_MAX_STEPS,
            interactive: false,
            console_out: writer,
            all_output: Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: timeline.clone(),
            last_stats: None,
        };
        let lifecycle: Arc<dyn FreeRunningLifecycle> = Arc::new(DomainScopeLifecycle {
            units: reset_units,
            host_memories,
            boot: boot_ctx,
        });
        lifecycles.insert(scope_id, lifecycle);
        specs.push((scope_id, scope));
    }
    Ok((specs, lifecycles))
}
