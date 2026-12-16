//! Generic root-platform preparation for firmware boot.
//!
//! All devices are realized by the manifest `Realizer`. This module only
//! connects generic component interfaces (console, host memory, metrics,
//! boundaries, PCI slots, children and host-poll units); architecture
//! specific devices and CPU wiring stay in the architecture module.

use super::arch::riscv::child::ChildMachine;
use super::arch::riscv::config::{RootConfig, RootRuntime};
use super::console::ConsoleState;
use super::hotplug;
use super::hotplug::BootSlotService;
use crate::*;
use rhetsim_component::Clock;
use rhetsim_core::bus::timing_coordinator::TimingCoordinator;
use rhetsim_core::unit::UnitId;
use rhetsim_manifest::{BusDesc, DomainView};
use rhetsim_realizer::{DomainRuntime, Realizer};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Generic services extracted from one realized root domain for a boot pass.
pub(crate) struct RootPlatform {
    pub(crate) domain: DomainRuntime,
    pub(crate) uart: Arc<dyn ConsoleIo>,
    pub(crate) aux_uart: Option<Arc<dyn ConsoleIo>>,
    pub(crate) boot_stop: Arc<AtomicBool>,
    pub(crate) dram_host: Arc<dyn HostMemory>,
    pub(crate) child_machines: Vec<Option<ChildMachine>>,
    pub(crate) poll_units: Vec<Arc<Mutex<Box<dyn Unit>>>>,
    pub(crate) slot_service: Option<BootSlotService>,
    pub(crate) timing: TimingCoordinator,
    pub(crate) kpu_unit: Option<KpuUnit>,
    pub(crate) kpu_config: serde_json::Value,
    pub(crate) ai2d_unit: Option<Ai2dUnit>,
    pub(crate) ai2d_config: serde_json::Value,
    pub(crate) metrics_units: Vec<Arc<Mutex<Box<dyn Unit>>>>,
}

fn unit_irq_sink(root: &DomainRuntime, id: &UnitId) -> Option<Arc<dyn IrqSink>> {
    let unit = root.units.get(id)?;
    let guard = unit.lock().ok()?;
    guard.as_irq_sink()
}

fn primary_irq_sink(root: &DomainRuntime, view: &DomainView<'_>) -> Option<Arc<dyn IrqSink>> {
    for bus in view.buses() {
        if let BusDesc::Irq { connections, .. } = bus {
            for connection in connections {
                if let Some(sink) = unit_irq_sink(root, &UnitId::new(connection.to.clone())) {
                    return Some(sink);
                }
            }
        }
    }
    None
}

pub(crate) fn unit_has_metric(unit: &Arc<Mutex<Box<dyn Unit>>>, name: &str) -> bool {
    let Ok(guard) = unit.lock() else {
        return false;
    };
    guard
        .metrics_source()
        .is_some_and(|source| source.metric_descs().iter().any(|desc| desc.name == name))
}

pub(crate) fn unit_metric(unit: &Arc<Mutex<Box<dyn Unit>>>, name: &str) -> u64 {
    let Ok(guard) = unit.lock() else {
        return 0;
    };
    guard
        .metrics_source()
        .and_then(|source| rhetsim_core::metrics::sample(&source.sample_metrics(), name))
        .unwrap_or(0)
}

pub(crate) fn sum_unit_metric(units: &[Arc<Mutex<Box<dyn Unit>>>], name: &str) -> u64 {
    units
        .iter()
        .map(|unit| unit_metric(unit, name))
        .fold(0u64, u64::saturating_add)
}

pub(crate) fn first_unit_metric(units: &[Arc<Mutex<Box<dyn Unit>>>], name: &str) -> u64 {
    units
        .iter()
        .map(|unit| unit_metric(unit, name))
        .find(|value| *value != 0)
        .unwrap_or(0)
}

fn view_unit_config(view: &DomainView<'_>, id: &UnitId) -> serde_json::Value {
    view.units()
        .iter()
        .find(|unit| unit.id == id.as_str())
        .map(|unit| unit.config.clone())
        .unwrap_or(serde_json::Value::Null)
}

fn console_for(root: &DomainRuntime, id: Option<&UnitId>) -> Option<Arc<dyn ConsoleIo>> {
    let ids: Vec<UnitId> = match id {
        Some(id) => vec![id.clone()],
        None => root
            .units
            .all_ids()
            .into_iter()
            .filter(|id| {
                root.units
                    .get(id)
                    .and_then(|unit| unit.lock().ok().map(|guard| guard.console_io().is_some()))
                    .unwrap_or(false)
            })
            .collect(),
    };
    for id in ids {
        let unit = root.units.get(&id)?;
        let guard = unit.lock().ok()?;
        if let Some(console) = guard.console_io() {
            return Some(console);
        }
    }
    None
}

/// Pick the root memory bus in manifest declaration order.
fn primary_memory_bus(
    root: &DomainRuntime,
    view: &DomainView<'_>,
) -> Option<Arc<rhetsim_core::bus::mem_bus::MemBus>> {
    for bus in view.buses() {
        if let BusDesc::Mem { id, .. } = bus {
            if let Some(bus) = root.buses.mem_buses.get(id.as_str()) {
                return Some(bus.clone());
            }
        }
    }
    let mut values = root.buses.mem_buses.values();
    let first = values.next()?.clone();
    values.next().is_none().then_some(first)
}

/// Pick the primary console in manifest declaration order, falling back to
/// registry order if the view and registry disagree.
fn primary_console(root: &DomainRuntime, view: &DomainView<'_>) -> Option<Arc<dyn ConsoleIo>> {
    for unit in view.units() {
        if let Some(console) = console_for(root, Some(&UnitId::new(unit.id.clone()))) {
            return Some(console);
        }
    }
    console_for(root, None)
}

/// Realize the root domain and prepare generic platform services/handles.
pub(crate) fn prepare_root_platform<'a>(
    cfg: &RootConfig<'a>,
    rt: &mut RootRuntime<'a>,
) -> Result<RootPlatform, cli::CliError> {
    let view = &cfg.view;
    let manifest_dir = cfg.manifest_dir.as_path();
    let root_views = cfg.root_views.clone();
    let slot_specs = &cfg.slot_specs;
    let slot_templates = &cfg.slot_templates;
    let slot_actions = cfg.slot_actions.clone();
    let interactive = cfg.interactive;
    let aux_uart_id: &str = &cfg.aux_uart_id;
    let frame_limit = cfg.frame_limit;

    let RootRuntime {
        boundaries,
        power,
        child_scopes,
        active_children,
        child_logs,
        hooks,
        console,
        all_output,
        reboots,
        dump_dram,
        dump_base,
        ..
    } = rt;
    let ConsoleState {
        uart_slot,
        console_out,
        aux_console_out,
        stop_slot,
        aux_uart_slot,
        ..
    } = console;

    hooks.begin_boot();
    reset_boot_boundaries(boundaries.as_mut_slice()).map_err(cli::CliError::runtime)?;
    boot::power::publish_power_states(boundaries.as_mut_slice(), power);
    let boot_stop = Arc::new(AtomicBool::new(false));
    if interactive {
        if let Ok(mut slot) = stop_slot.lock() {
            *slot = boot_stop.clone();
        }
    }

    let (catalog, registry) = catalog_and_registry().map_err(cli::CliError::runtime)?;
    let mut realizer = Realizer::with_catalog_and_registry(Arc::new(catalog), registry)
        .with_clock(Clock::manual());
    if let Some(timeline) = report::timeline::active() {
        realizer = realizer.with_timeline(timeline);
    }
    let root = realizer
        .realize_root_domain_with_views(cfg.expanded, manifest_dir, root_views.clone())
        .map_err(|error| cli::CliError::runtime(format!("cannot realize root domain: {error}")))?;

    let dram_host = root
        .host_memory
        .values()
        .find(|host| host.base() == cfg.dram_base)
        .or_else(|| root.host_memory.values().next())
        .cloned()
        .ok_or_else(|| cli::CliError::runtime("root domain has no host memory target"))?;
    *dump_dram = Some(Arc::clone(&dram_host));
    *dump_base = dram_host.base();

    let root_bus = primary_memory_bus(&root, view)
        .ok_or_else(|| cli::CliError::runtime("root boot requires a memory bus"))?;

    let uart_console = primary_console(&root, view)
        .ok_or_else(|| cli::CliError::runtime("root domain has no console-capable unit"))?;
    uart_console.set_console(interactive);
    if let Ok(mut slot) = uart_slot.lock() {
        *slot = Some(Arc::clone(&uart_console));
    }

    let aux_uart: Option<Arc<dyn ConsoleIo>> = if aux_console_out.is_some() {
        if aux_uart_id.is_empty() {
            None
        } else {
            let console = console_for(&root, Some(&UnitId::new(aux_uart_id))).ok_or_else(|| {
                cli::CliError::runtime(format!(
                    "auxiliary console unit '{aux_uart_id}' is missing or exposes no console"
                ))
            })?;
            if let Ok(mut slot) = aux_uart_slot.lock() {
                *slot = Some(Arc::clone(&console));
            }
            let base = view.target_base(aux_uart_id).unwrap_or(0);
            info!(target: "boot", "  AUX UART @ 0x{:08X}  ({})", base, aux_uart_id);
            Some(console)
        }
    } else {
        None
    };

    if let Some(limit) = frame_limit {
        for id in root.units.all_ids() {
            if let Some(unit) = root.units.get(&id) {
                if let Ok(guard) = unit.lock() {
                    if let Some(limit_sink) = guard.boot_limit() {
                        limit_sink.set_limit(limit);
                    }
                }
            }
        }
    }

    let mut metrics_units = Vec::new();
    let mut kpu_unit: Option<KpuUnit> = None;
    let mut kpu_config = serde_json::Value::Null;
    let mut ai2d_unit: Option<Ai2dUnit> = None;
    let mut ai2d_config = serde_json::Value::Null;
    for id in root.units.all_ids() {
        let Some(handle) = root.units.get(&id) else {
            continue;
        };
        let has_metrics = handle
            .lock()
            .map(|guard| guard.metrics_source().is_some())
            .unwrap_or(false);
        if !has_metrics {
            continue;
        }
        metrics_units.push(Arc::clone(&handle));
        if unit_has_metric(&handle, "kpu_steps") && kpu_unit.is_none() {
            kpu_config = view_unit_config(view, &id);
            let unit = KpuUnit::from_unit(Arc::clone(&handle)).map_err(cli::CliError::runtime)?;
            let base = view.target_base(id.as_str()).unwrap_or(0);
            let irq = view.irq_number(id.as_str()).unwrap_or(0);
            info!(
                target: "boot",
                "  KPU     @ 0x{:08X}  (IRQ {}, model={})",
                base,
                irq,
                unit.model_name()
            );
            kpu_unit = Some(unit);
        } else if unit_has_metric(&handle, "output_pixels") && ai2d_unit.is_none() {
            ai2d_config = view_unit_config(view, &id);
            let unit = Ai2dUnit::from_unit(Arc::clone(&handle)).map_err(cli::CliError::runtime)?;
            let base = view.target_base(id.as_str()).unwrap_or(0);
            let irq = view.irq_number(id.as_str()).unwrap_or(0);
            info!(
                target: "boot",
                "  AI2D    @ 0x{:08X}  (IRQ {}, model={})",
                base,
                irq,
                unit.model_name()
            );
            ai2d_unit = Some(unit);
        }
    }
    let timing = TimingCoordinator::new("boot-timing");
    if let Some(kpu) = &kpu_unit {
        kpu.add_timing(&timing).map_err(|error| {
            cli::CliError::runtime(format!("cannot register KPU timing: {error}"))
        })?;
    }
    if let Some(ai2d) = &ai2d_unit {
        ai2d.add_timing(&timing).map_err(|error| {
            cli::CliError::runtime(format!("cannot register AI2D timing: {error}"))
        })?;
    }

    let irq_sink = primary_irq_sink(&root, view);
    let slot_service = hotplug::prepare_root_slots(
        &root,
        slot_specs,
        slot_templates,
        slot_actions,
        Arc::clone(&root_bus),
        manifest_dir,
        irq_sink,
    )?;

    arm_boot_boundaries(boundaries.as_mut_slice()).map_err(cli::CliError::runtime)?;

    let mut child_machines = boot::power::prepare_boot_children(
        active_children.as_slice(),
        child_scopes.as_mut_slice(),
        power,
        manifest_dir,
        !cfg.jit_disabled,
        *reboots > 0,
    )
    .map_err(cli::CliError::runtime)?;
    if !cfg.boot.sequence.is_empty() {
        let mut backend = boot::sequence::CliBootBackend {
            children: active_children.as_slice(),
            machines: &mut child_machines,
            scopes: child_scopes.as_mut_slice(),
            power: &mut *power,
            boundaries: boundaries.as_mut_slice(),
            logs: child_logs.as_mut_slice(),
            console_out,
            all_output: &mut *all_output,
            manifest_dir,
            jit: !cfg.jit_disabled,
            root_released: false,
        };
        rhetsim_runtime::BootSequencer::run(&mut backend, &cfg.boot.sequence)
            .map_err(|error| cli::CliError::runtime(format!("boot sequence: {error}")))?;
        info!(
            target: "boot",
            "boot sequence: {} step(s) complete (root_released={})",
            cfg.boot.sequence.len(),
            backend.root_released
        );
    }

    let poll_units: Vec<Arc<Mutex<Box<dyn Unit>>>> = root
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| root.units.get(&id))
        .filter(|unit| {
            unit.lock()
                .map(|guard| guard.needs_host_poll())
                .unwrap_or(false)
        })
        .collect();

    Ok(RootPlatform {
        domain: root,
        uart: uart_console,
        aux_uart,
        boot_stop,
        dram_host,
        child_machines,
        poll_units,
        slot_service,
        timing,
        kpu_unit,
        kpu_config,
        ai2d_unit,
        ai2d_config,
        metrics_units,
    })
}
