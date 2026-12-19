//! Free-running scope assembly for the boot platform.
//!
//! This entry-owned adapter extracts realized executable units through the
//! catalog `Executable` role, applies generic machine-core tuning through the
//! `MachineCoreControl` contract (JIT switch, direct DRAM, big-core handoff,
//! local core view) and hands plain `Box<dyn Unit>` values to the shared
//! `rhetsim-control` scope/lifecycle builders. Scope assembly, hart
//! conversion and power lifecycle live in control/foundation.

use super::*;
use rhetsim_control::{
    build_domain_lifecycle, build_free_running_scope, default_free_running_tuning,
    discover_console, free_running_platform, FreeRunningPlatformGroup, FreeRunningSpec,
};
use rhetsim_core::boot::BootContext;
use rhetsim_core::irq::{IrqProvider, TimerSource};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::UnitCaps;

/// Console writer that tees engine-drained UART bytes into the platform
/// output buffers and the configured log/stdout sink.
struct ChildSink {
    index: usize,
    child_sink: Option<SharedSink>,
    root_sink: SharedSink,
}

struct SinkWriter {
    buffers: Arc<Mutex<OutputBuffers>>,
    target: SharedSink,
    child: Option<ChildSink>,
}

impl SinkWriter {
    fn root(buffers: Arc<Mutex<OutputBuffers>>, target: SharedSink) -> Self {
        Self {
            buffers,
            target,
            child: None,
        }
    }

    fn child(
        buffers: Arc<Mutex<OutputBuffers>>,
        index: usize,
        child_sink: SharedSink,
        root_sink: SharedSink,
    ) -> Self {
        Self {
            buffers,
            target: Arc::clone(&child_sink),
            child: Some(ChildSink {
                index,
                child_sink: Some(child_sink),
                root_sink,
            }),
        }
    }
}

impl IoWrite for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut wrote_child_log = false;
        {
            let mut target = self.target.lock_or_recover();
            if let Some(writer) = target.as_mut() {
                writer.write_all(buf)?;
                let _ = writer.flush();
                wrote_child_log = true;
            }
        }
        let mut mirror_root = false;
        if let Some(child) = &self.child {
            // A child without --child-uart-log shares the primary sink so its
            // console output is visible (boot-sequence SCP output).
            let has_log = child
                .child_sink
                .as_ref()
                .is_some_and(|sink| sink.lock_or_recover().is_some());
            if !has_log {
                let mut root = child.root_sink.lock_or_recover();
                if let Some(writer) = root.as_mut() {
                    let _ = writer.write_all(buf);
                    let _ = writer.flush();
                }
                mirror_root = true;
            }
            {
                let mut buffers = self.buffers.lock_or_recover();
                if let Some(bytes) = buffers.children.get_mut(child.index) {
                    bytes.extend_from_slice(buf);
                }
                if mirror_root {
                    buffers.root.extend_from_slice(buf);
                }
            }
            let _ = wrote_child_log;
        } else {
            let mut buffers = self.buffers.lock_or_recover();
            buffers.root.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        {
            let mut target = self.target.lock_or_recover();
            if let Some(writer) = target.as_mut() {
                writer.flush()?;
            }
        }
        Ok(())
    }
}

fn domain_desc<'a>(
    expanded: &'a ExpandedManifest,
    path: &DomainPath,
) -> Option<&'a rhetsim_manifest::DomainDesc> {
    if path.is_root() {
        expanded.root()
    } else {
        let leaf = path.as_str().rsplit('.').next().unwrap_or(path.as_str());
        expanded.domains.iter().find(|domain| domain.id == leaf)
    }
}

fn cpu_unit_ids(
    expanded: &ExpandedManifest,
    path: &DomainPath,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Vec<UnitId> {
    domain_desc(expanded, path)
        .map(|domain| {
            domain
                .units
                .iter()
                .filter(|unit| {
                    rhetsim_kit::behavior::class_has_role(
                        Some(catalog),
                        &unit.kind,
                        rhetsim_kit::ComponentRole::Executable,
                    )
                })
                .map(|unit| path.qualify(&unit.id))
                .collect()
        })
        .unwrap_or_default()
}

fn declared_unit_ids(expanded: &ExpandedManifest, path: &DomainPath) -> Vec<UnitId> {
    domain_desc(expanded, path)
        .map(|domain| {
            domain
                .units
                .iter()
                .map(|unit| path.qualify(&unit.id))
                .collect()
        })
        .unwrap_or_default()
}

fn remove_unit_from_built(built: &mut BuiltPlatform, ids: &[UnitId]) {
    built
        .exec_units
        .retain(|(id, _, _)| !ids.iter().any(|unit_id| unit_id.as_str() == id));
    for scope in &mut built.scopes {
        scope.units.retain(|unit| {
            !ids.iter()
                .any(|unit_id| unit_id == unit.lock_or_recover().id())
        });
    }
}

fn take_executable_units(
    built: &mut BuiltPlatform,
    path: &DomainPath,
    ids: &[UnitId],
) -> Result<Vec<Box<dyn Unit>>, String> {
    let domain = built
        .platform
        .domain_mut(path)
        .ok_or_else(|| format!("domain '{}' is missing after realization", path.as_str()))?;
    let mut units = Vec::with_capacity(ids.len());
    for id in ids {
        let unit = domain
            .units
            .take(id)
            .ok_or_else(|| format!("CPU unit '{}' is missing after realization", id.as_str()))?;
        units.push(unit);
    }
    Ok(units)
}

fn console_by_id(
    domain: &rhetsim_realizer::DomainRuntime,
    id: &UnitId,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Option<Arc<dyn ConsoleIo>> {
    let unit = domain.units.get(id)?;
    let guard = unit.lock_or_recover();
    if !rhetsim_kit::behavior::class_has_role(
        Some(catalog),
        guard.kind(),
        rhetsim_kit::ComponentRole::Console,
    ) {
        return None;
    }
    guard.console_io()
}

fn primary_irq_sink(
    root: &rhetsim_realizer::DomainRuntime,
    view: &DomainView<'_>,
) -> Option<Arc<dyn rhetsim_core::irq::IrqSink>> {
    for bus in view.buses() {
        if let rhetsim_manifest::BusDesc::Irq { connections, .. } = bus {
            for connection in connections {
                let id = UnitId::new(connection.to.clone());
                if let Some(unit) = root.units.get(&id) {
                    {
                        let guard = unit.lock_or_recover();
                        if let Some(sink) = guard.as_irq_sink() {
                            return Some(sink);
                        }
                    }
                }
            }
        }
    }
    None
}

fn view_unit_config(view: &DomainView<'_>, id: &UnitId) -> serde_json::Value {
    view.units()
        .iter()
        .find(|unit| unit.id == id.as_str())
        .map(|unit| unit.config.clone())
        .unwrap_or(serde_json::Value::Null)
}

#[allow(clippy::too_many_arguments)]
fn hart_irq_providers(domain: &rhetsim_realizer::DomainRuntime) -> Vec<Arc<dyn IrqProvider>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter_map(|unit| unit.lock_or_recover().as_irq_provider())
        .collect()
}

/// Collect the domain's platform timers through the foundation contract.
fn timer_sources(domain: &rhetsim_realizer::DomainRuntime) -> Vec<Arc<dyn TimerSource>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter_map(|unit| unit.lock_or_recover().as_timer_source())
        .collect()
}

/// Collect the non-executable units of a domain as its power-lifecycle reset
/// set (units that opt out via `Unit::reset_on_domain_lifecycle` are skipped
/// by the shared lifecycle itself).
fn reset_units_of(domain: &rhetsim_realizer::DomainRuntime) -> Vec<Arc<Mutex<Box<dyn Unit>>>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter(|unit| !unit.lock_or_recover().caps().contains(UnitCaps::EXECUTABLE))
        .collect()
}

/// Boot-context provider for a child scope lifecycle: cold boots re-prepare
/// the context from disk so reboot paths reload manifest assets.
fn child_boot_provider(
    prep: &Arc<PreparedBoot>,
    path: &DomainPath,
) -> impl Fn() -> Result<Option<BootContext>, String> + Send + Sync + 'static {
    let expanded = Arc::clone(&prep.expanded);
    let manifest_dir = prep.manifest_dir.clone();
    let catalog = Arc::clone(&prep.catalog);
    let path = path.clone();
    move || {
        let view = DomainView::at(&expanded, &path).map_err(|error| error.to_string())?;
        let Some(boot) = view.boot().cloned() else {
            return Ok(None);
        };
        let (dram_base, _) = rhetsim_manifest::boot_plan::domain_dram(&view, &catalog);
        let context = rhetsim_realizer::prepare_boot_context(
            &expanded,
            &path,
            &boot,
            &manifest_dir,
            dram_base,
            &[],
            &catalog,
            None,
        )
        .map_err(|error| error.to_string())?;
        info!(
            target: "boot",
            "active child '{}' boot context reloaded ({}, dtb={})",
            path.as_str(),
            if boot.kernel.is_some() { "linux" } else { "bare-metal" },
            if boot.kernel.is_none() {
                "none"
            } else if boot.dtb.is_some() {
                "manifest"
            } else {
                "generated"
            }
        );
        Ok(Some(context))
    }
}

/// Assemble the per-scope tuning: shared control defaults plus the boot
/// contract marker/early-stop behavior.
fn boot_tuning(init_marker: bool, early_stop: bool) -> MttcgTuning {
    let mut tuning = default_free_running_tuning();
    if init_marker {
        tuning.init_marker = INIT_OK_MARKER.to_vec();
    }
    tuning.early_stop_on_init = early_stop;
    tuning
}

pub(super) fn attach_boot(
    built: &mut BuiltPlatform,
    expanded: &ExpandedManifest,
    prep: &Arc<PreparedBoot>,
    buffers: &Arc<Mutex<OutputBuffers>>,
    shared: &Arc<Mutex<BootShared>>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> Result<(), String> {
    let root_path = DomainPath::root();
    let root_view = DomainView::root(expanded).map_err(|error| error.to_string())?;
    let root_scope = built
        .platform
        .root()
        .execution
        .scope
        .ok_or_else(|| "root domain has no execution scope".to_string())?;
    let exit_sinks: Vec<Arc<dyn ShutdownSink>> = built.shutdown_sinks_for(&root_path).to_vec();
    let pci_host = rhetsim_pci::find_any_pci_host(&built.platform.services);

    {
        let mut shared = shared.lock_or_recover();
        shared.hooks.begin_boot();
        shared.timeline = timeline.clone();
        shared.pending_exit = None;
        shared.last_request = None;
    }

    let root_domain = built.platform.root();
    let root_providers = hart_irq_providers(root_domain);
    let root_timers = timer_sources(root_domain);
    let root_timer = root_timers
        .first()
        .cloned()
        .ok_or_else(|| "root domain has no timer source".to_string())?;
    let root_uart = discover_console(
        root_domain,
        &declared_unit_ids(expanded, &root_path),
        Some(prep.catalog.as_ref()),
    )
    .ok_or_else(|| "root domain has no console-capable unit".to_string())?;
    root_uart.set_console(prep.interactive && !prep.session_mode);
    {
        let mut slot = prep.console.uart_slot.lock_or_recover();
        *slot = Some(Arc::clone(&root_uart));
    }

    let aux_uart: Option<Arc<dyn ConsoleIo>> = if prep.aux_console_enabled {
        let id = prep.console.aux_uart_id.as_str();
        if id.is_empty() {
            None
        } else {
            let console =
                console_by_id(root_domain, &UnitId::new(id), &prep.catalog).ok_or_else(|| {
                    format!("auxiliary console unit '{id}' is missing or exposes no console")
                })?;
            {
                let mut slot = prep.console.aux_uart_slot.lock_or_recover();
                *slot = Some(Arc::clone(&console));
            }
            let base = root_view.target_base(id).unwrap_or(0);
            info!(target: "boot", "  AUX UART @ 0x{:08X}  ({})", base, id);
            Some(console)
        }
    } else {
        None
    };

    let root_stop = Arc::new(AtomicBool::new(false));
    if prep.interactive && !prep.session_mode {
        {
            let mut slot = prep.console.stop_slot.lock_or_recover();
            *slot = Arc::clone(&root_stop);
        }
    }

    if let Some(limit) = prep.frame_limit {
        for id in root_domain.units.all_ids() {
            if let Some(unit) = root_domain.units.get(&id) {
                {
                    let guard = unit.lock_or_recover();
                    if let Some(limit_sink) = guard.boot_limit() {
                        limit_sink.set_limit(limit);
                    }
                }
            }
        }
    }

    // Metrics, component profile hooks and timing models.
    let mut metrics_units = Vec::new();
    let mut profile_devices: Vec<ProfileDevice> = Vec::new();
    type TimedUnit = (UnitId, &'static str, Arc<Mutex<Box<dyn Unit>>>);
    let mut timed_units: Vec<TimedUnit> = Vec::new();
    let mut unit_ids: Vec<UnitId> = root_view
        .units()
        .iter()
        .map(|unit| UnitId::new(unit.id.clone()))
        .collect();
    for id in root_domain.units.all_ids() {
        if !unit_ids.contains(&id) {
            unit_ids.push(id);
        }
    }
    for id in unit_ids {
        let Some(handle) = root_domain.units.get(&id) else {
            continue;
        };
        let (has_metrics, timed, unit_kind) = {
            let mut guard = handle.lock_or_recover();
            let has_metrics = guard.metrics_source().is_some();
            let timed = guard
                .timing_model()
                .map(|model| model.timing_kind() != TimingKind::Untimed)
                .unwrap_or(false);
            (has_metrics, timed, guard.kind())
        };
        if has_metrics {
            metrics_units.push(Arc::clone(&handle));
        }
        if timed {
            timed_units.push((id.clone(), unit_kind, Arc::clone(&handle)));
        }
        let config = view_unit_config(&root_view, &id);
        if let Some(device) = ProfileDevice::from_unit(Arc::clone(&handle), &config) {
            if !profile_devices
                .iter()
                .any(|existing| existing.key() == device.key())
            {
                let base = root_view.target_base(id.as_str()).unwrap_or(0);
                let irq = root_view.irq_number(id.as_str()).unwrap_or(0);
                info!(
                    target: "boot",
                    "  {:<8}@ 0x{:08X}  (IRQ {}, model={})",
                    device.label(),
                    base,
                    irq,
                    device.model()
                );
                profile_devices.push(device);
            }
        }
    }
    let timing = Arc::new(TimingCoordinator::new("boot-timing"));
    for (id, kind, handle) in timed_units {
        timing
            .add_model(
                id,
                kind,
                Arc::new(crate::UnitTimingModel::new(handle)) as Arc<dyn SharedTimingModel>,
            )
            .map_err(|error| format!("cannot register timing for {kind}: {error}"))?;
    }

    // Fabric QoS timed adapters join the same coordinator so boundary DMA
    // traffic shapes fabric timing on the guest clock axis; completions are
    // drained into the timeline as observed QoS events.
    let fabric_qos: Vec<Arc<rhetsim_core::qos::TimedQosAdapter>> = built
        .platform
        .boundaries()
        .iter()
        .filter_map(|boundary| boundary.timed_qos())
        .collect();
    for (index, adapter) in fabric_qos.iter().enumerate() {
        timing
            .add_model(
                UnitId::new(format!("fabric-qos-{index}")),
                "fabric-qos",
                Arc::clone(adapter) as Arc<dyn SharedTimingModel>,
            )
            .map_err(|error| format!("cannot register fabric QoS timing: {error}"))?;
    }

    // PCI host IRQ routing (shared with the hotplug slot controller).
    if let Some(host) = pci_host.clone() {
        if let Some(sink) = primary_irq_sink(root_domain, &root_view) {
            let mut host_guard = host.lock_or_recover();
            host_guard.set_endpoint_irq_sink(Arc::clone(&sink));
            let irq_base = crate::PCI_INTX_IRQ_BASE;
            let lines = crate::PCI_INTX_LINES_PER_PORT;
            host_guard.set_root_port_irq_handler(Box::new(move |gsi: u8, level: bool| {
                let port = u32::from(gsi.saturating_sub(rhetsim_pci::ROOT_PORT_GSI_BASE));
                let irq = irq_base + port * lines + 1;
                let _ = if level {
                    sink.raise(irq)
                } else {
                    sink.lower(irq)
                };
            }));
        }
    }

    let poll_units: Vec<Arc<Mutex<Box<dyn Unit>>>> = root_domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| root_domain.units.get(&id))
        .filter(|unit| unit.lock_or_recover().needs_host_poll())
        .collect();

    let root_dram_base = rhetsim_manifest::boot_plan::domain_dram(&root_view, &prep.catalog).0;
    let root_dram_host = root_domain
        .host_memory
        .values()
        .find(|host| host.base() == root_dram_base)
        .or_else(|| root_domain.host_memory.values().next())
        .cloned()
        .ok_or_else(|| "root domain has no host memory target".to_string())?;
    {
        let mut shared = shared.lock_or_recover();
        shared.dump_dram = Some(Arc::clone(&root_dram_host));
        shared.dump_base = root_dram_host.base();
    }

    // Extract root CPUs into free-running harts. A shared-device manifest
    // may leave the root domain as a pure device provider; its execution
    // domains are attached below on one shared platform group.
    let root_ids = cpu_unit_ids(expanded, &root_path, &prep.catalog);
    let shared_group_children: Vec<&DomainPath> = prep
        .active_children
        .iter()
        .filter(|path| {
            built
                .platform
                .domain(path)
                .and_then(|domain| domain.shared_devices.as_ref())
                .is_some_and(|binding| binding.provider.is_root())
        })
        .collect();
    let shared_group_harts: usize = shared_group_children
        .iter()
        .map(|path| cpu_unit_ids(expanded, path, &prep.catalog).len())
        .sum::<usize>()
        + root_ids.len();
    let shared_group = if !shared_group_children.is_empty() {
        Some(FreeRunningPlatformGroup::new(
            root_providers.clone(),
            root_timers.clone(),
            Some(Arc::clone(&root_uart)),
        ))
    } else {
        None
    };

    let poll_io_fn: Option<Arc<dyn Fn() + Send + Sync>> = if poll_units.is_empty() {
        None
    } else {
        let units = poll_units;
        Some(Arc::new(move || {
            for unit in &units {
                {
                    let guard = unit.lock_or_recover();
                    guard.poll_host();
                }
            }
        }))
    };
    let ns_per_tick = 1_000_000_000 / TIMEBASE_HZ;
    let device_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let device_poll_fn: Arc<dyn Fn() + Send + Sync> = {
        let timing = Arc::clone(&timing);
        let timer = Arc::clone(&root_timer);
        let slot = Arc::clone(&device_error);
        let stop = Arc::clone(&root_stop);
        let fabric_qos = fabric_qos.clone();
        let qos_timeline = timeline.clone();
        Arc::new(move || {
            if let Err(error) = timing.advance_ticks(timer.time_ticks(), ns_per_tick) {
                {
                    let mut error_slot = slot.lock_or_recover();
                    if error_slot.is_none() {
                        *error_slot = Some(format!("timing advance failed: {error}"));
                    }
                }
                stop.store(true, Ordering::Release);
            }
            for adapter in &fabric_qos {
                for completion in adapter.drain_completions() {
                    if let Some(timeline) = &qos_timeline {
                        timeline.lock_or_recover().record_observed(
                            completion.ready_ns,
                            rhetsim_core::time::ClockDomain::Sim,
                            "qos.completion",
                            format!(
                                "id={} arrival={} start={} ready={} latency={} transfer={} queue_delay={}",
                                completion.id,
                                completion.arrival_ns,
                                completion.start_ns,
                                completion.ready_ns,
                                completion.latency_ns,
                                completion.transfer_ns,
                                completion.queue_delay_ns
                            ),
                        );
                    }
                }
            }
        })
    };
    let hook_deadline = Arc::new(AtomicU64::new(u64::MAX));
    let device_next_fn: Arc<dyn Fn() -> Option<u64> + Send + Sync> = {
        let timing = Arc::clone(&timing);
        let hook_deadline = Arc::clone(&hook_deadline);
        Arc::new(move || {
            let timing_tick = timing
                .next_event_ns()
                .map(|ns| ns.div_ceil(ns_per_tick))
                .unwrap_or(u64::MAX);
            let hook_tick = hook_deadline.load(Ordering::Acquire);
            let next = timing_tick.min(hook_tick);
            (next != u64::MAX).then_some(next)
        })
    };

    if !root_ids.is_empty() {
        remove_unit_from_built(built, &root_ids);
        let mut root_cpus = take_executable_units(built, &root_path, &root_ids)?;
        if prep.jit_disabled {
            for unit in &mut root_cpus {
                if let Some(control) = unit.as_machine_control() {
                    control.set_jit_enabled(false);
                }
            }
        }
        let mut mttcg_mode = if prep.mttcg_active {
            prep.mttcg.effective_mode(!prep.jit_disabled)
        } else {
            MttcgMode::Safe
        };
        if prep.mttcg_active && mttcg_mode == MttcgMode::Fast && !cfg!(target_arch = "x86_64") {
            warn!(
                target: "boot",
                "MTTCG fast mode is only validated on x86-64; using safe mode"
            );
            mttcg_mode = MttcgMode::Safe;
        }
        let root_multi = root_cpus.len() > 1;
        let mut use_direct = if root_multi {
            prep.mttcg_active && mttcg_mode == MttcgMode::Fast
        } else {
            true
        };
        if root_multi && prep.mttcg_active && mttcg_mode == MttcgMode::Fast {
            match root_dram_host.enable_mttcg_raw() {
                Some(dm) => info!(
                    target: "boot",
                    "MTTCG fast mode: raw DRAM at 0x{:08X} ({} MiB)",
                    dm.base(),
                    dm.size() / (1024 * 1024)
                ),
                None => {
                    warn!(
                        target: "boot",
                        "DRAM buffer is not 8-byte aligned; falling back to MTTCG safe mode"
                    );
                    mttcg_mode = MttcgMode::Safe;
                    use_direct = false;
                }
            }
        }
        if use_direct {
            let (ptr, base, size) = root_dram_host.host_info();
            for unit in &mut root_cpus {
                if let Some(control) = unit.as_machine_control() {
                    control.set_direct_memory(ptr, base, size);
                }
            }
        }
        let mut big_entry = None;
        if let Some(big) = &prep.big_core {
            if root_cpus.len() < 2 {
                return Err("big-core firmware requires at least two harts".to_string());
            }
            let protocol = root_cpus[0]
                .as_boot_protocol()
                .ok_or_else(|| "boot core does not expose a boot protocol".to_string())?;
            let entry = protocol
                .load_aux_image(&big.data, big.addr)
                .map_err(|error| error.to_string())?;
            big_entry = Some(entry);
            info!(
                target: "boot",
                "  Big core  0x{:08X} (harts 1..{})",
                entry,
                root_cpus.len()
            );
        }
        for (hart, unit) in root_cpus.iter_mut().enumerate() {
            if let Some(control) = unit.as_machine_control() {
                control
                    .configure_boot_handoff(hart, big_entry, prep.local_core_view)
                    .map_err(|error| error.to_string())?;
            } else if big_entry.is_some() {
                return Err(format!(
                    "executable unit '{}' does not support auxiliary boot images",
                    unit.id().as_str()
                ));
            }
        }
        info!(
            target: "boot",
            "  {} hart(s) wired; entry set at realize",
            root_cpus.len()
        );

        let root_config = MttcgConfig {
            enabled: prep.mttcg_active || root_multi,
            mode: Some(mttcg_mode),
            clock: prep.mttcg.clock,
            slice: prep.mttcg.slice,
        };
        let root_engine_interactive = prep.root_engine_interactive;
        let platform = if let Some(group) = &shared_group {
            group.platform(
                root_cpus.len(),
                shared_group_harts.max(1) as u64,
                Some(Arc::clone(&root_uart)),
                false,
            )
        } else {
            free_running_platform(
                root_cpus.len(),
                root_providers.clone(),
                root_timers.clone(),
                Some(Arc::clone(&root_uart)),
            )
        };
        let units: Vec<Box<dyn Unit>> = root_cpus;
        let console_out: Option<Box<dyn IoWrite + Send>> = if root_engine_interactive {
            None
        } else {
            Some(Box::new(SinkWriter::root(
                Arc::clone(buffers),
                Arc::clone(&prep.console.root_sink),
            )))
        };
        let root_spec = build_free_running_scope(
            FreeRunningSpec {
                platform,
                config: root_config,
                mode: mttcg_mode,
                tuning: boot_tuning(true, prep.early_stop_on_init),
                stop: Arc::clone(&root_stop),
                max_steps: prep.max_steps,
                interactive: root_engine_interactive,
                console_out,
                poll_io: poll_io_fn.as_ref().map(|poll| {
                    let poll = Arc::clone(poll);
                    Box::new(move || poll()) as Box<dyn Fn() + Send + Sync>
                }),
                device_poll: Some({
                    let poll = Arc::clone(&device_poll_fn);
                    Box::new(move || poll())
                }),
                device_next_event: Some({
                    let next = Arc::clone(&device_next_fn);
                    Box::new(move || next())
                }),
                timeline: timeline.clone(),
                hart_base: 0,
            },
            units,
        )?;
        built.free_running.push((root_scope, root_spec));
    }

    // Active child domains: extract CPUs, build per-domain scopes and power
    // lifecycles through the shared control builder.
    let mut child_scopes = Vec::new();
    let mut child_uarts = Vec::new();
    let mut child_hook_timers = Vec::new();
    let mut shared_console_assigned = false;
    for (index, child_path) in prep.active_children.iter().enumerate() {
        let child_domain = built.platform.domain(child_path).ok_or_else(|| {
            format!(
                "active child '{}' is missing after realization",
                child_path.as_str()
            )
        })?;
        let child_scope = child_domain.execution.scope.ok_or_else(|| {
            format!(
                "active child '{}' has no execution scope",
                child_path.as_str()
            )
        })?;
        let shared_binding = child_domain
            .shared_devices
            .clone()
            .filter(|binding| binding.provider.is_root());
        let is_shared = shared_binding.is_some();
        let child_timer: Arc<dyn TimerSource> = if is_shared {
            Arc::clone(&root_timer)
        } else {
            timer_sources(child_domain)
                .into_iter()
                .next()
                .ok_or_else(|| format!("child '{}' has no timer source", child_path.as_str()))?
        };
        let child_uart = if is_shared {
            if !shared_console_assigned {
                Arc::clone(&root_uart)
            } else {
                aux_uart.clone().unwrap_or_else(|| Arc::clone(&root_uart))
            }
        } else {
            discover_console(
                child_domain,
                &declared_unit_ids(expanded, child_path),
                Some(prep.catalog.as_ref()),
            )
            .ok_or_else(|| format!("child '{}' has no console UART", child_path.as_str()))?
        };
        child_hook_timers.push(Arc::clone(&child_timer));
        let child_timers = timer_sources(child_domain);
        let child_providers = if is_shared {
            child_domain.shared_providers.clone()
        } else {
            hart_irq_providers(child_domain)
        };
        let child_view = DomainView::at(expanded, child_path).map_err(|error| error.to_string())?;
        let (child_dram_base, child_dram_size) =
            rhetsim_manifest::boot_plan::domain_dram(&child_view, &prep.catalog);
        let child_dram_host = if is_shared {
            Arc::clone(&root_dram_host)
        } else {
            child_domain
                .host_memory
                .values()
                .find(|host| host.base() == child_dram_base && host.size() == child_dram_size)
                .or_else(|| child_domain.host_memory.values().next())
                .cloned()
                .ok_or_else(|| format!("child '{}' has no host memory", child_path.as_str()))?
        };
        let power_state = built
            .platform
            .power_state(child_path)
            .unwrap_or(rhetsim_kit::DomainPowerState::On);
        // Snapshot the lifecycle inputs while `child_domain` is borrowed.
        let host_memories: Vec<Arc<dyn HostMemory>> =
            child_domain.host_memory.values().cloned().collect();
        let reset_units = reset_units_of(child_domain);
        let child_ids = cpu_unit_ids(expanded, child_path, &prep.catalog);
        remove_unit_from_built(built, &child_ids);
        let mut child_cpus = take_executable_units(built, child_path, &child_ids)?;
        if child_cpus.is_empty() {
            return Err(format!("child '{}' has no CPU", child_path.as_str()));
        }
        if prep.jit_disabled {
            for unit in &mut child_cpus {
                if let Some(control) = unit.as_machine_control() {
                    control.set_jit_enabled(false);
                }
            }
        }
        let child_multi = child_cpus.len() > 1;
        if is_shared {
            if prep.local_core_view {
                for (hart, unit) in child_cpus.iter_mut().enumerate() {
                    if let Some(control) = unit.as_machine_control() {
                        control
                            .configure_boot_handoff(hart, None, true)
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
        } else if !child_multi {
            let (ptr, base, size) = child_dram_host.host_info();
            for unit in &mut child_cpus {
                if let Some(control) = unit.as_machine_control() {
                    control.set_direct_memory(ptr, base, size);
                }
            }
        }
        let child_entry = child_cpus[0]
            .as_machine_control()
            .and_then(|control| control.entry_pc())
            .unwrap_or(0);
        let boot_desc = child_view.boot().cloned().unwrap_or_default();
        let is_linux = boot_desc.kernel.is_some();
        if is_shared {
            let hart_base = shared_binding
                .as_ref()
                .map(|binding| binding.hart_base)
                .unwrap_or(0);
            info!(
                target: "boot",
                "shared-device domain '{}' entry 0x{:08X} in scope {} (harts={}, provider=root, hart_base={})",
                child_path.as_str(),
                child_entry,
                child_scope,
                child_cpus.len(),
                hart_base
            );
        } else {
            info!(
                target: "boot",
                "active child '{}' entry 0x{:08X} in scope {} ({}, dtb={})",
                child_path.as_str(),
                child_entry,
                child_scope,
                if is_linux { "linux" } else { "bare-metal" },
                if !is_linux {
                    "none"
                } else if boot_desc.dtb.is_some() {
                    "manifest"
                } else {
                    "generated"
                }
            );
        }
        info!(
            target: "boot",
            "active child '{}' power={} scope={} machine={}",
            child_path.as_str(),
            power_state.name(),
            child_scope,
            if matches!(
                power_state,
                rhetsim_kit::DomainPowerState::On
                    | rhetsim_kit::DomainPowerState::Suspended
            ) {
                "built"
            } else {
                "none"
            }
        );
        let child_config = MttcgConfig {
            enabled: child_multi,
            mode: Some(MttcgMode::Safe),
            clock: prep.mttcg.clock,
            slice: prep.mttcg.slice,
        };
        let shared_primary = is_shared && !shared_console_assigned;
        if shared_primary {
            shared_console_assigned = true;
        }
        let child_platform = if let Some(group) = &shared_group {
            let console = if shared_primary {
                Some(Arc::clone(&child_uart))
            } else {
                None
            };
            group.platform(
                child_cpus.len(),
                shared_group_harts.max(1) as u64,
                console,
                false,
            )
        } else {
            free_running_platform(
                child_cpus.len(),
                child_providers,
                child_timers,
                Some(Arc::clone(&child_uart)),
            )
        };
        let hart_base = shared_binding
            .as_ref()
            .map(|binding| binding.hart_base as usize)
            .unwrap_or(0);
        let units: Vec<Box<dyn Unit>> = child_cpus;
        let child_console_out: Option<Box<dyn IoWrite + Send>> = if shared_primary {
            if prep.root_engine_interactive {
                None
            } else {
                Some(Box::new(SinkWriter::root(
                    Arc::clone(buffers),
                    Arc::clone(&prep.console.root_sink),
                )))
            }
        } else if is_shared {
            None
        } else {
            Some(Box::new(SinkWriter::child(
                Arc::clone(buffers),
                index,
                Arc::clone(&prep.console.child_sinks[index]),
                Arc::clone(&prep.console.root_sink),
            )))
        };
        let child_spec = build_free_running_scope(
            FreeRunningSpec {
                platform: child_platform,
                config: child_config,
                mode: MttcgMode::Safe,
                tuning: boot_tuning(is_shared, is_shared && prep.early_stop_on_init),
                stop: Arc::clone(&root_stop),
                max_steps: u64::MAX,
                // Children always drain their UART into their sink/buffers, even
                // when the root console runs interactively on the terminal.
                interactive: false,
                console_out: child_console_out,
                poll_io: if shared_primary {
                    poll_io_fn.as_ref().map(|poll| {
                        let poll = Arc::clone(poll);
                        Box::new(move || poll()) as Box<dyn Fn() + Send + Sync>
                    })
                } else {
                    None
                },
                device_poll: if shared_primary {
                    Some({
                        let poll = Arc::clone(&device_poll_fn);
                        Box::new(move || poll())
                    })
                } else {
                    None
                },
                device_next_event: if shared_primary {
                    Some({
                        let next = Arc::clone(&device_next_fn);
                        Box::new(move || next())
                    })
                } else {
                    None
                },
                timeline: timeline.clone(),
                hart_base,
            },
            units,
        )?;
        built.free_running.push((child_scope, child_spec));

        // Power lifecycle: cold boots re-prepare the boot context from disk
        // (reboot asset reload); power-off discards device/memory/hart state.
        let lifecycle = build_domain_lifecycle(
            reset_units,
            host_memories,
            child_boot_provider(prep, child_path),
        );
        built.free_running_lifecycles.insert(child_scope, lifecycle);
        child_scopes.push(child_scope);
        child_uarts.push(child_uart);
    }

    let hooks = BootPlatformHooks {
        prep: Arc::clone(prep),
        shared: Arc::clone(shared),
        buffers: Arc::clone(buffers),
        root_scope,
        child_scopes,
        hook_deadline,
        child_halted_logged: vec![false; prep.active_children.len()],
        root_stop,
        root_uart,
        aux_uart,
        child_uarts,
        child_timers: child_hook_timers,
        timer: root_timer,
        exit_sinks,
        timing,
        metrics_units,
        profile_devices,
        dump_dram: Some(root_dram_host),
        dump_base: root_dram_base,
        slots_next_action: 0,
        uart_input_sent: false,
        aux_input_sent: false,
        timed_uart_sent: vec![false; prep.console.timed_uart_inputs.len()],
        timed_aux_sent: vec![false; prep.console.timed_aux_inputs.len()],
        child_input_sent: vec![false; prep.console.child_uart_inputs.len()],
        child_scans: vec![0; prep.active_children.len()],
        dump_done: false,
        device_error,
    };
    built.hooks = Some(Box::new(hooks));
    Ok(())
}
