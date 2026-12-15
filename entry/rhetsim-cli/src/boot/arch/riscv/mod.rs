//! Root-machine boot orchestration: prepare, reboot loop and exit reporting.
//!
//! The machine is assembled per boot in [`machine`] and executed by [`run`];
//! this module owns configuration preparation, reboot handling and results.

mod child_dtb;
mod config;
pub(crate) mod hotplug;
pub(crate) mod machine;
mod run;

pub(crate) use child_dtb::prepare_child_dtb;

use crate::cli::args::ParsedArgs;
use crate::*;
use rhetsim_manifest::DomainView;
use rhetsim_misc_sifive_test::ResetRequest;
use std::path::Path;

/// Validate the RISC-V root-domain requirements for a firmware boot.
pub(crate) fn validate_root(view: &DomainView<'_>) -> Result<(), String> {
    for kind in [
        "rhetsim-mem-dram",
        "rhetsim-intc-clint",
        "rhetsim-intc-plic",
    ] {
        if view.first_of_kind(kind).is_none() {
            return Err(format!("boot requires a {kind} unit"));
        }
    }
    if view.units_of_kind("rhetsim-cpu-riscv").next().is_none() {
        return Err("boot requires at least one rhetsim-cpu-riscv unit".to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn boot_firmware(
    plan: &mut BootPlan<'_>,
    manifest_dir: &Path,
    parsed: &ParsedArgs,
    max_steps: u64,
    interactive: bool,
    diag: &cli::logging::Options,
    timeline_output: Option<&report::timeline::TimelineOutput>,
    em1: Option<&composition::adapters::em1::Em1Binding>,
) -> Result<(), cli::CliError> {
    let (cfg, mut rt) = config::prepare(
        plan,
        manifest_dir,
        parsed,
        max_steps,
        interactive,
        diag,
        em1,
    )?;

    report::timeline::record(
        timeline_output,
        0,
        rhetsim_core::time::ClockDomain::Sim,
        "boot.start",
        format!(
            "manifest={} max_steps={} harts={}",
            cfg.view.name(),
            cfg.max_steps,
            cfg.num_harts
        ),
    );

    loop {
        let mut machine = machine::assemble_machine(&cfg, &mut rt)?;
        let run = run::run_boot(&cfg, &mut rt, &mut machine, timeline_output)?;
        let media = if machine.vse_unit.is_some() || machine.isp_unit.is_some() {
            let frames = machine
                .vse_unit
                .as_ref()
                .map(|vse| vse.frames())
                .unwrap_or(0)
                + machine
                    .isp_unit
                    .as_ref()
                    .map(|isp| isp.frames())
                    .unwrap_or(0);
            let kpu_jobs = machine.kpu_unit.as_ref().map(|kpu| kpu.jobs()).unwrap_or(0);
            let first_checksum = if let Some(isp) = machine.isp_unit.as_ref() {
                isp.first_checksum()
            } else {
                machine
                    .vse_unit
                    .as_ref()
                    .map(|vse| vse.first_checksum())
                    .unwrap_or(0)
            };
            Some(profiles::MediaStats {
                frames,
                kpu_jobs,
                first_checksum,
            })
        } else {
            None
        };
        rt.hooks.finish(&profiles::Finish {
            kpu: machine.kpu_unit.as_ref(),
            kpu_config: &machine.kpu_config,
            ai2d: machine.ai2d_unit.as_ref(),
            ai2d_config: &machine.ai2d_config,
            media,
        });
        rt.steps_total += run.steps;
        rt.idle_ticks_total += run.idle_ticks;

        let request = machine.finisher.take_request();
        rt.last_pc = machine.cpus[0].pc();
        rt.last_mode = machine.cpus[0].priv_mode();
        rt.last_halted = machine.cpus.iter().all(|c| c.is_halted());

        match request {
            Some(ResetRequest::PowerOff) => {
                info!(target: "boot", "guest poweroff requested");
                rt.poweroff = true;
                rt.exit_time_ns = rt
                    .timeline_base_ns
                    .saturating_add(clint_ticks_to_ns(machine.clint.mtime()));
                report::timeline::record(
                    timeline_output,
                    rt.exit_time_ns,
                    rhetsim_core::time::ClockDomain::Sim,
                    "boot.poweroff",
                    format!("steps={}", run.steps),
                );
                break;
            }
            Some(ResetRequest::Failure) => {
                error!(target: "boot", "guest reported failure via the SiFive test finisher");
                rt.guest_failure = true;
                rt.exit_time_ns = rt
                    .timeline_base_ns
                    .saturating_add(clint_ticks_to_ns(machine.clint.mtime()));
                report::timeline::record(
                    timeline_output,
                    rt.exit_time_ns,
                    rhetsim_core::time::ClockDomain::Sim,
                    "boot.failure",
                    format!("steps={}", run.steps),
                );
                break;
            }
            Some(ResetRequest::Reset) => {
                if rt.reboots >= cfg.max_reboots {
                    warn!(target: "boot", "guest reset requested but --max-reboots ({}) is exhausted", cfg.max_reboots);
                    rt.reset_exhausted = true;
                    rt.exit_time_ns = rt
                        .timeline_base_ns
                        .saturating_add(clint_ticks_to_ns(machine.clint.mtime()));
                    report::timeline::record(
                        timeline_output,
                        rt.exit_time_ns,
                        rhetsim_core::time::ClockDomain::Sim,
                        "boot.reset_exhausted",
                        format!("reboots={} max_reboots={}", rt.reboots, cfg.max_reboots),
                    );
                    break;
                }
                rt.reboots += 1;
                info!(
                    target: "boot",
                    "guest reset: rebooting ({}/{})",
                    rt.reboots,
                    cfg.max_reboots
                );
                report::timeline::record(
                    timeline_output,
                    rt.timeline_base_ns
                        .saturating_add(clint_ticks_to_ns(machine.clint.mtime())),
                    rhetsim_core::time::ClockDomain::Sim,
                    "boot.reboot",
                    format!("reboot={}/{}", rt.reboots, cfg.max_reboots),
                );
                rt.timeline_base_ns = rt
                    .timeline_base_ns
                    .saturating_add(clint_ticks_to_ns(machine.clint.mtime()));
                continue;
            }
            None => {
                rt.exit_time_ns = rt
                    .timeline_base_ns
                    .saturating_add(clint_ticks_to_ns(machine.clint.mtime()));
                break;
            }
        }
    }

    if rt.console.dump_at_ticks.is_none() {
        if let Some(dram) = rt.dump_dram.as_ref() {
            dump_guest_memory(dram.as_ref(), rt.dump_base, &cfg.mem_dumps);
        }
    }
    if let Some(dram) = rt.dump_dram.as_ref() {
        dump_guest_memory_bin(dram.as_ref(), rt.dump_base, &cfg.mem_bin_dumps);
    }

    report::timeline::record(
        timeline_output,
        rt.exit_time_ns,
        rhetsim_core::time::ClockDomain::Sim,
        "boot.exit",
        format!(
            "steps={} idle_ticks={} poweroff={} failure={} reset_exhausted={}",
            rt.steps_total, rt.idle_ticks_total, rt.poweroff, rt.guest_failure, rt.reset_exhausted
        ),
    );
    if let Some(output) = timeline_output {
        report::timeline::finish(output);
    }

    let _aux_input_thread = rt.console.aux_input_thread.take();
    drop(rt.console.raw_guard.take());
    drop(rt.console.stdin_thread.take());

    if cfg.interactive {
        info!(
            target: "boot",
            "Exited ({} steps, {} harts, {} idle ticks)",
            rt.steps_total, cfg.num_harts, rt.idle_ticks_total
        );
        if rt.guest_failure {
            return Err(cli::CliError::runtime("guest reported failure"));
        }
    } else {
        if let Some(mut writer) = rt.console.console_out.take() {
            let _ = writer.flush();
        }
        if let Some(path) = rt.console.uart_log_path.as_deref() {
            info!(
                target: "console",
                "UART output written to {} ({} bytes)",
                path,
                rt.all_output.len()
            );
        }

        info!(
            target: "boot",
            steps = rt.steps_total,
            harts = cfg.num_harts,
            idle_ticks = rt.idle_ticks_total,
            halted = rt.last_halted,
            pc = format_args!("0x{:X}", rt.last_pc),
            mode = rt.last_mode,
            "simulation finished"
        );

        if rt.guest_failure {
            return Err(cli::CliError::runtime("guest reported failure"));
        }
        if !rt.console.child_stop_markers.is_empty() {
            if rt.child_stop_completed {
                info!(target: "boot", "Boot SUCCESS: child stop marker(s) reached");
                return Ok(());
            }
            warn!(
                target: "boot",
                "Boot INCOMPLETE: child stop markers were not reached ({} bytes output in {} steps)",
                rt.all_output.len(),
                rt.steps_total
            );
            return Err(cli::CliError::runtime(
                "child stop markers were not reached",
            ));
        }
        if rt.poweroff {
            info!(target: "boot", "Boot SUCCESS: guest powered off");
            return Ok(());
        }
        if rt.reset_exhausted {
            return Ok(());
        }

        let output_str = String::from_utf8_lossy(&rt.all_output);
        if output_str.contains("as init process") {
            info!(target: "boot", "Boot SUCCESS: Linux started its init process");
        } else if let Some(reason) = rt.hooks.completed_without_init() {
            info!(target: "boot", "Boot SUCCESS: {reason}");
        } else {
            warn!(target: "boot", "Boot INCOMPLETE: Linux never started an init process ({} bytes output in {} steps)",
                rt.all_output.len(), rt.steps_total);
            return Err(cli::CliError::runtime(
                "Linux never started an init process",
            ));
        }
    }
    Ok(())
}
