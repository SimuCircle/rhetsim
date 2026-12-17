//! Free-running scope assembly for the RISC-V boot platform.
//!
//! This entry-owned adapter consumes realized CPU units and attaches the
//! shared `rhetsim-control` MTTCG platform plus per-component hart adapters.
//! It is the documented Option B boundary: concrete RISC-V CPU configuration
//! (JIT switch, direct DRAM, big-core handoff) stays here while the shared
//! platform/contract assembly lives in control/foundation.

use super::*;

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
            let mut target = self.target.lock().unwrap_or_else(|e| e.into_inner());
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
                .is_some_and(|sink| sink.lock().map(|slot| slot.is_some()).unwrap_or(false));
            if !has_log {
                let mut root = child.root_sink.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(writer) = root.as_mut() {
                    let _ = writer.write_all(buf);
                    let _ = writer.flush();
                }
                mirror_root = true;
            }
            if let Ok(mut buffers) = self.buffers.lock() {
                if let Some(bytes) = buffers.children.get_mut(child.index) {
                    bytes.extend_from_slice(buf);
                }
                if mirror_root {
                    buffers.root.extend_from_slice(buf);
                }
            }
            let _ = wrote_child_log;
        } else if let Ok(mut buffers) = self.buffers.lock() {
            buffers.root.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Ok(mut target) = self.target.lock() {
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

fn cpu_unit_ids(expanded: &ExpandedManifest, path: &DomainPath) -> Vec<UnitId> {
    domain_desc(expanded, path)
        .map(|domain| {
            domain
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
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
            unit.lock()
                .map(|guard| !ids.iter().any(|unit_id| unit_id == guard.id()))
                .unwrap_or(true)
        });
    }
}

fn take_cpus(
    built: &mut BuiltPlatform,
    path: &DomainPath,
    ids: &[UnitId],
) -> Result<Vec<RiscvCpu>, String> {
    let domain = built
        .platform
        .domain_mut(path)
        .ok_or_else(|| format!("domain '{}' is missing after realization", path.as_str()))?;
    let mut cpus = Vec::with_capacity(ids.len());
    for id in ids {
        let unit = domain
            .units
            .take(id)
            .ok_or_else(|| format!("CPU unit '{}' is missing after realization", id.as_str()))?;
        let any = unit
            .into_any()
            .ok_or_else(|| format!("CPU unit '{}' cannot be extracted", id.as_str()))?;
        let cpu = *any
            .downcast::<RiscvCpu>()
            .map_err(|_| format!("CPU unit '{}' has an unexpected type", id.as_str()))?;
        cpus.push(cpu);
    }
    Ok(cpus)
}

fn primary_console_for(
    domain: &rhetsim_realizer::DomainRuntime,
    expanded: &ExpandedManifest,
    path: &DomainPath,
) -> Option<Arc<dyn ConsoleIo>> {
    if let Some(desc) = domain_desc(expanded, path) {
        for unit in &desc.units {
            let id = path.qualify(&unit.id);
            if let Some(handle) = domain.units.get(&id) {
                if let Ok(guard) = handle.lock() {
                    if let Some(console) = guard.console_io() {
                        return Some(console);
                    }
                }
            }
        }
    }
    crate::boot::find_console(domain, None)
}

fn console_by_id(
    domain: &rhetsim_realizer::DomainRuntime,
    id: &UnitId,
) -> Option<Arc<dyn ConsoleIo>> {
    let unit = domain.units.get(id)?;
    let guard = unit.lock().ok()?;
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
                    if let Ok(guard) = unit.lock() {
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

fn find_pci_host(
    root: &rhetsim_realizer::DomainRuntime,
) -> Option<Arc<Mutex<rhetsim_pci::PciHost>>> {
    for id in root.units.all_ids() {
        let unit = root.units.get(&id)?;
        let guard = unit.lock().ok()?;
        let Some(handle) = guard.shared_handle() else {
            continue;
        };
        if let Ok(host) = handle.downcast::<Mutex<rhetsim_pci::PciHost>>() {
            return Some(host);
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
fn hart_irq_providers(domain: &rhetsim_realizer::DomainRuntime) -> Vec<Arc<dyn HartIrqProvider>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter_map(|unit| {
            unit.lock()
                .ok()
                .and_then(|guard| guard.as_hart_irq_provider())
        })
        .collect()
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

    if let Ok(mut shared) = shared.lock() {
        shared.hooks.begin_boot();
        shared.timeline = timeline.clone();
    }

    let root_domain = built.platform.root();
    let root_providers = hart_irq_providers(root_domain);
    let clint: Arc<Clint> = find_shared(root_domain)
        .ok_or_else(|| "root machine requires a RISC-V CLINT unit".to_string())?;
    let _plic: Arc<Plic> = find_shared(root_domain)
        .ok_or_else(|| "root machine requires a RISC-V PLIC unit".to_string())?;
    let finisher: Option<Arc<SiFiveTest>> = find_shared(root_domain);
    let root_uart = primary_console_for(root_domain, expanded, &root_path)
        .ok_or_else(|| "root domain has no console-capable unit".to_string())?;
    root_uart.set_console(prep.interactive && !prep.session_mode);
    if let Ok(mut slot) = prep.console.uart_slot.lock() {
        *slot = Some(Arc::clone(&root_uart));
    }

    let aux_uart: Option<Arc<dyn ConsoleIo>> = if prep.aux_console_enabled {
        let id = prep.console.aux_uart_id.as_str();
        if id.is_empty() {
            None
        } else {
            let console = console_by_id(root_domain, &UnitId::new(id)).ok_or_else(|| {
                format!("auxiliary console unit '{id}' is missing or exposes no console")
            })?;
            if let Ok(mut slot) = prep.console.aux_uart_slot.lock() {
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
    if let Some(finisher) = &finisher {
        finisher.reset_state();
        finisher.set_stop(Arc::clone(&root_stop));
    }
    if prep.interactive && !prep.session_mode {
        if let Ok(mut slot) = prep.console.stop_slot.lock() {
            *slot = Arc::clone(&root_stop);
        }
    }

    if let Some(limit) = prep.frame_limit {
        for id in root_domain.units.all_ids() {
            if let Some(unit) = root_domain.units.get(&id) {
                if let Ok(guard) = unit.lock() {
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
            let mut guard = handle
                .lock()
                .map_err(|_| "unit registry mutex poisoned".to_string())?;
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

    // PCI host IRQ routing (shared with the hotplug slot controller).
    if let Some(host) = find_pci_host(root_domain) {
        if let Some(sink) = primary_irq_sink(root_domain, &root_view) {
            let mut host_guard = host
                .lock()
                .map_err(|_| "PCI host bridge lock poisoned".to_string())?;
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
        .filter(|unit| {
            unit.lock()
                .map(|guard| guard.needs_host_poll())
                .unwrap_or(false)
        })
        .collect();

    let root_dram_base = rhetsim_manifest::boot_plan::domain_dram(&root_view).0;
    let root_dram_host = root_domain
        .host_memory
        .values()
        .find(|host| host.base() == root_dram_base)
        .or_else(|| root_domain.host_memory.values().next())
        .cloned()
        .ok_or_else(|| "root domain has no host memory target".to_string())?;
    {
        let mut shared = shared.lock().unwrap_or_else(|error| error.into_inner());
        shared.dump_dram = Some(Arc::clone(&root_dram_host));
        shared.dump_base = root_dram_host.base();
    }

    // Extract root CPUs into free-running harts. A shared-device manifest
    // may leave the root domain as a pure device provider; its execution
    // domains are attached below on one shared platform group.
    let root_ids = cpu_unit_ids(expanded, &root_path);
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
        .map(|path| cpu_unit_ids(expanded, path).len())
        .sum::<usize>()
        + root_ids.len();
    let shared_group = if !shared_group_children.is_empty() {
        Some(rhetsim_control::FreeRunningPlatformGroup::new(
            root_providers.clone(),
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
                if let Ok(guard) = unit.lock() {
                    guard.poll_host();
                }
            }
        }))
    };
    let ns_per_tick = 1_000_000_000 / TIMEBASE_HZ;
    let device_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let device_poll_fn: Arc<dyn Fn() + Send + Sync> = {
        let timing = Arc::clone(&timing);
        let clint = Arc::clone(&clint);
        let slot = Arc::clone(&device_error);
        let stop = Arc::clone(&root_stop);
        Arc::new(move || {
            if let Err(error) = timing.advance_ticks(clint.mtime(), ns_per_tick) {
                if let Ok(mut error_slot) = slot.lock() {
                    if error_slot.is_none() {
                        *error_slot = Some(format!("timing advance failed: {error}"));
                    }
                }
                stop.store(true, Ordering::Release);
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
        let mut root_cpus = take_cpus(built, &root_path, &root_ids)?;
        if prep.jit_disabled {
            for cpu in &mut root_cpus {
                cpu.set_jit_enabled(false);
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
            for cpu in &mut root_cpus {
                cpu.set_dram_direct(ptr, base, size);
            }
        }
        if let Some(big) = &prep.big_core {
            if root_cpus.len() < 2 {
                return Err("big-core firmware requires at least two harts".to_string());
            }
            let big_entry = BootProtocol::load_aux_image(&mut root_cpus[0], &big.data, big.addr)
                .map_err(|error| error.to_string())?;
            for (hart, cpu) in root_cpus.iter_mut().enumerate() {
                if prep.local_core_view {
                    cpu.set_hartid(0);
                    cpu.set_reg(10, 0);
                }
                if hart > 0 {
                    cpu.set_reg(11, 0);
                    cpu.set_pc(big_entry);
                }
            }
            info!(
                target: "boot",
                "  Big core  0x{:08X} (harts 1..{})",
                big_entry,
                root_cpus.len()
            );
        } else if prep.local_core_view {
            for cpu in &mut root_cpus {
                cpu.set_hartid(0);
                cpu.set_reg(10, 0);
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
            rhetsim_control::free_running_platform(
                root_cpus.len(),
                root_providers.clone(),
                Some(Arc::clone(&root_uart)),
            )
        };
        let harts: Vec<Box<dyn rhetsim_core::backend::mttcg::MttcgHart>> =
            std::mem::take(&mut root_cpus)
                .into_iter()
                .enumerate()
                .map(|(hart, cpu)| Box::new(cpu).into_mttcg_hart_boxed(hart, Arc::clone(&platform)))
                .collect();
        let console_out: Option<Box<dyn IoWrite + Send>> = if root_engine_interactive {
            None
        } else {
            Some(Box::new(SinkWriter::root(
                Arc::clone(buffers),
                Arc::clone(&prep.console.root_sink),
            )))
        };
        let root_spec = FreeRunningScope {
            harts,
            platform,
            config: root_config,
            mode: mttcg_mode,
            tuning: MttcgTuning {
                timebase_hz: TIMEBASE_HZ,
                idle_slice_ticks: IDLE_SLICE_TICKS,
                idle_batch_jump: IDLE_BATCH_JUMP,
                idle_horizon_ticks: IDLE_HORIZON_TICKS,
                idle_batch_rounds: IDLE_BATCH_ROUNDS,
                init_marker: INIT_OK_MARKER.to_vec(),
                early_stop_on_init: prep.early_stop_on_init,
            },
            stop: Arc::clone(&root_stop),
            max_steps: prep.max_steps,
            interactive: root_engine_interactive,
            console_out,
            all_output: Vec::new(),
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
            last_stats: None,
        };
        built.free_running.push((root_scope, root_spec));
    }

    // Active child domains: extract CPUs, build per-domain platforms/scopes.
    let mut child_scopes = Vec::new();
    let mut child_uarts = Vec::new();
    let mut child_clints = Vec::new();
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
        let child_clint: Arc<Clint> = if is_shared {
            Arc::clone(&clint)
        } else {
            find_shared(child_domain)
                .ok_or_else(|| format!("child '{}' has no CLINT", child_path.as_str()))?
        };
        if !is_shared {
            let _child_plic: Arc<Plic> = find_shared(child_domain)
                .ok_or_else(|| format!("child '{}' has no PLIC", child_path.as_str()))?;
        }
        let child_uart = if is_shared {
            if !shared_console_assigned {
                Arc::clone(&root_uart)
            } else {
                aux_uart.clone().unwrap_or_else(|| Arc::clone(&root_uart))
            }
        } else {
            crate::boot::find_console(child_domain, None)
                .ok_or_else(|| format!("child '{}' has no console UART", child_path.as_str()))?
        };
        let child_providers = if is_shared {
            child_domain.shared_providers.clone()
        } else {
            hart_irq_providers(child_domain)
        };
        let child_view = DomainView::at(expanded, child_path).map_err(|error| error.to_string())?;
        let (child_dram_base, child_dram_size) =
            rhetsim_manifest::boot_plan::domain_dram(&child_view);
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
        let child_ids = cpu_unit_ids(expanded, child_path);
        remove_unit_from_built(built, &child_ids);
        let mut child_cpus = take_cpus(built, child_path, &child_ids)?;
        if child_cpus.is_empty() {
            return Err(format!("child '{}' has no CPU", child_path.as_str()));
        }
        if prep.jit_disabled {
            for cpu in &mut child_cpus {
                cpu.set_jit_enabled(false);
            }
        }
        let child_multi = child_cpus.len() > 1;
        if is_shared {
            if prep.local_core_view {
                for cpu in &mut child_cpus {
                    cpu.set_hartid(0);
                    cpu.set_reg(10, 0);
                }
            }
        } else if !child_multi {
            let (ptr, base, size) = child_dram_host.host_info();
            for cpu in &mut child_cpus {
                cpu.set_dram_direct(ptr, base, size);
            }
        }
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
                child_cpus[0].pc(),
                child_scope,
                child_cpus.len(),
                hart_base
            );
        } else {
            info!(
                target: "boot",
                "active child '{}' entry 0x{:08X} in scope {} ({}, dtb={})",
                child_path.as_str(),
                child_cpus[0].pc(),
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
        child_clints.push(Arc::clone(&child_clint));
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
            rhetsim_control::free_running_platform(
                child_cpus.len(),
                child_providers,
                Some(Arc::clone(&child_uart)),
            )
        };
        let hart_base = shared_binding
            .as_ref()
            .map(|binding| binding.hart_base as usize)
            .unwrap_or(0);
        let child_harts: Vec<Box<dyn rhetsim_core::backend::mttcg::MttcgHart>> =
            std::mem::take(&mut child_cpus)
                .into_iter()
                .enumerate()
                .map(|(hart, cpu)| {
                    Box::new(cpu)
                        .into_mttcg_hart_boxed(hart + hart_base, Arc::clone(&child_platform))
                })
                .collect();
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
        let child_spec = FreeRunningScope {
            harts: child_harts,
            platform: child_platform,
            config: child_config,
            mode: MttcgMode::Safe,
            tuning: MttcgTuning {
                timebase_hz: TIMEBASE_HZ,
                idle_slice_ticks: IDLE_SLICE_TICKS,
                idle_batch_jump: IDLE_BATCH_JUMP,
                idle_horizon_ticks: IDLE_HORIZON_TICKS,
                idle_batch_rounds: IDLE_BATCH_ROUNDS,
                init_marker: if is_shared {
                    INIT_OK_MARKER.to_vec()
                } else {
                    Vec::new()
                },
                early_stop_on_init: is_shared && prep.early_stop_on_init,
            },
            stop: Arc::clone(&root_stop),
            max_steps: u64::MAX,
            // Children always drain their UART into their sink/buffers, even
            // when the root console runs interactively on the terminal.
            interactive: false,
            console_out: child_console_out,
            all_output: Vec::new(),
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
            last_stats: None,
        };
        built.free_running.push((child_scope, child_spec));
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
        child_clints,
        clint,
        finisher,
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
