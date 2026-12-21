//! Active child domain scope and power-lifecycle attachment.

use super::super::*;
use super::domain::{
    cpu_unit_ids, declared_unit_ids, hart_irq_providers, remove_unit_from_built,
    take_executable_units, timer_sources,
};
use super::lifecycle::{boot_tuning, child_boot_provider, reset_units_of};
use super::root::RootAttachment;
use super::sink::SinkWriter;
use rhetsim_control::{
    build_domain_lifecycle, build_free_running_scope, discover_console, free_running_platform,
    FreeRunningSpec,
};
use rhetsim_core::irq::TimerSource;

pub(super) struct ChildAttachment {
    pub(super) scopes: Vec<ScopeId>,
    pub(super) uarts: Vec<Arc<dyn ConsoleIo>>,
    pub(super) timers: Vec<Arc<dyn TimerSource>>,
}

pub(super) fn attach_children(
    built: &mut BuiltPlatform,
    expanded: &ExpandedManifest,
    prep: &Arc<PreparedBoot>,
    buffers: &Arc<Mutex<OutputBuffers>>,
    root: &RootAttachment,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> Result<ChildAttachment, String> {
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
            Arc::clone(&root.root_timer)
        } else {
            timer_sources(child_domain)
                .into_iter()
                .next()
                .ok_or_else(|| format!("child '{}' has no timer source", child_path.as_str()))?
        };
        let child_uart = if is_shared {
            if !shared_console_assigned {
                Arc::clone(&root.root_uart)
            } else {
                root.aux_uart
                    .clone()
                    .unwrap_or_else(|| Arc::clone(&root.root_uart))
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
            Arc::clone(&root.root_dram_host)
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
                if let Some(control) =
                    unit.capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
                {
                    control.set_jit_enabled(false);
                }
            }
        }
        let child_multi = child_cpus.len() > 1;
        if is_shared {
            if prep.local_core_view {
                for (hart, unit) in child_cpus.iter_mut().enumerate() {
                    if let Some(control) =
                        unit.capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
                    {
                        control
                            .configure_boot_handoff(hart, None, true)
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
        } else if !child_multi {
            let (ptr, base, size) = child_dram_host.host_info();
            for unit in &mut child_cpus {
                if let Some(control) =
                    unit.capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
                {
                    control.set_direct_memory(ptr, base, size);
                }
            }
        }
        let child_entry = child_cpus[0]
            .capability_mut::<rhetsim_kit::unit::MachineCoreControlCapability>()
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
        let child_platform = if let Some(group) = &root.shared_group {
            let console = if shared_primary {
                Some(Arc::clone(&child_uart))
            } else {
                None
            };
            group.platform(child_cpus.len(), console, false)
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
                stop: Arc::clone(&root.root_stop),
                max_steps: u64::MAX,
                // Children always drain their UART into their sink/buffers, even
                // when the root console runs interactively on the terminal.
                interactive: false,
                console_out: child_console_out,
                poll_io: if shared_primary {
                    root.poll_io_fn.as_ref().map(|poll| {
                        let poll = Arc::clone(poll);
                        Box::new(move || poll()) as Box<dyn Fn() + Send + Sync>
                    })
                } else {
                    None
                },
                device_poll: if shared_primary {
                    Some({
                        let poll = Arc::clone(&root.device_poll_fn);
                        Box::new(move || poll())
                    })
                } else {
                    None
                },
                device_next_event: if shared_primary {
                    Some({
                        let next = Arc::clone(&root.device_next_fn);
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
        built.has_free_running = true;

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

    Ok(ChildAttachment {
        scopes: child_scopes,
        uarts: child_uarts,
        timers: child_hook_timers,
    })
}
