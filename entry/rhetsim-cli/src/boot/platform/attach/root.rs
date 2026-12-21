//! Root domain attachment: console, timing, device pollers and root scope.

use super::super::*;
use super::domain::{
    console_by_id, cpu_unit_ids, declared_unit_ids, hart_irq_providers, primary_irq_sink,
    remove_unit_from_built, take_executable_units, timer_sources, view_unit_config,
};
use super::lifecycle::boot_tuning;
use super::sink::SinkWriter;
use rhetsim_control::{
    build_free_running_scope, discover_console, free_running_platform, FreeRunningPlatformGroup,
    FreeRunningSpec,
};
use rhetsim_core::irq::TimerSource;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::UnitCaps;

pub(super) struct RootAttachment {
    pub(super) root_scope: ScopeId,
    pub(super) exit_sinks: Vec<Arc<dyn ShutdownSink>>,
    pub(super) root_timer: Arc<dyn TimerSource>,
    pub(super) root_uart: Arc<dyn ConsoleIo>,
    pub(super) aux_uart: Option<Arc<dyn ConsoleIo>>,
    pub(super) root_stop: Arc<AtomicBool>,
    pub(super) root_dram_base: u64,
    pub(super) root_dram_host: Arc<dyn HostMemory>,
    pub(super) shared_group: Option<FreeRunningPlatformGroup>,
    pub(super) poll_io_fn: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) device_poll_fn: Arc<dyn Fn() + Send + Sync>,
    pub(super) device_next_fn: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    pub(super) hook_deadline: Arc<AtomicU64>,
    pub(super) device_error: Arc<Mutex<Option<String>>>,
    pub(super) timing: Arc<TimingCoordinator>,
    pub(super) metrics_units: Vec<Arc<Mutex<Box<dyn Unit>>>>,
    pub(super) profile_devices: Vec<ProfileDevice>,
}

pub(super) fn attach_root(
    built: &mut BuiltPlatform,
    expanded: &ExpandedManifest,
    prep: &Arc<PreparedBoot>,
    buffers: &Arc<Mutex<OutputBuffers>>,
    shared: &Arc<Mutex<BootShared>>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> Result<RootAttachment, String> {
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
                    if let Some(limit_sink) =
                        guard.capability_owned::<rhetsim_kit::unit::BootLimitCapability>()
                    {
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
        let (has_metrics, timed, executable, unit_kind) = {
            let mut guard = handle.lock_or_recover();
            let has_metrics = guard
                .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
                .is_some();
            let timed = guard
                .capability_mut::<rhetsim_kit::unit::TimingModelCapability>()
                .map(|model| model.timing_kind() != TimingKind::Untimed)
                .unwrap_or(false);
            (
                has_metrics,
                timed,
                UnitCaps::of(&**guard).contains(UnitCaps::EXECUTABLE),
                guard.kind(),
            )
        };
        // Executable units are handed to the boot scopes by value below;
        // retaining an Arc handle here would prevent `UnitRegistry::take`
        // from consuming them.
        if has_metrics && !executable {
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
        .filter(|unit| {
            unit.lock_or_recover()
                .capability::<rhetsim_core::unit::HostPollCapability>()
                .is_some_and(|poll| poll.needs_host_poll())
        })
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
    let has_shared_group_children = prep.active_children.iter().any(|path| {
        built
            .platform
            .domain(path)
            .and_then(|domain| domain.shared_devices.as_ref())
            .is_some_and(|binding| binding.provider.is_root())
    });
    let shared_group = if has_shared_group_children {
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
                    if let Some(poll) = guard.capability::<rhetsim_core::unit::HostPollCapability>()
                    {
                        poll.poll_host();
                    }
                }
            }
        }))
    };
    let ns_per_tick = 1_000_000_000 / TIMEBASE_HZ;
    let device_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let timing_poller = Arc::new(rhetsim_control::SerializedTimingPoller::new(Arc::clone(
        &timing,
    )));
    let device_poll_fn: Arc<dyn Fn() + Send + Sync> = {
        let poller = Arc::clone(&timing_poller);
        let timer = Arc::clone(&root_timer);
        let slot = Arc::clone(&device_error);
        let stop = Arc::clone(&root_stop);
        let fabric_qos = fabric_qos.clone();
        let qos_timeline = timeline.clone();
        Arc::new(move || {
            // Shared scopes call this hook from parallel slice threads.
            // Serialize the timer read and coordinator advance so an older
            // snapshot cannot arrive after a newer one and move time
            // backwards.
            if let Err(error) = poller.advance_ticks(timer.as_ref(), ns_per_tick) {
                {
                    let mut error_slot = slot.lock_or_recover();
                    if error_slot.is_none() {
                        *error_slot = Some(format!("timing advance failed: {error}"));
                    }
                }
                stop.store(true, Ordering::Release);
            }
            rhetsim_control::drain_qos_completions(&fabric_qos, qos_timeline.as_ref());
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
                if let Some(control) =
                    unit.capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
                {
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
                if let Some(control) =
                    unit.capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
                {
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
                .capability_mut::<rhetsim_kit::unit::BootProtocolCapability>()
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
            if let Some(control) =
                unit.capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
            {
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
            group.platform(root_cpus.len(), Some(Arc::clone(&root_uart)), false)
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
        built.has_free_running = true;
    }

    Ok(RootAttachment {
        root_scope,
        exit_sinks,
        root_timer,
        root_uart,
        aux_uart,
        root_stop,
        root_dram_base,
        root_dram_host,
        shared_group,
        poll_io_fn,
        device_poll_fn,
        device_next_fn,
        hook_deadline,
        device_error,
        timing,
        metrics_units,
        profile_devices,
    })
}
