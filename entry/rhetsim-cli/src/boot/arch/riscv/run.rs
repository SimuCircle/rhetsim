//! Root machine execution loop for one boot.

use crate::boot::arch::riscv::config::{RootConfig, RootRuntime};
use crate::boot::arch::riscv::machine::RootMachine;
use crate::boot::console::ConsoleState;
use crate::*;
use rhetsim_core::bus::timing_coordinator::TimingCoordinator;
use rhetsim_cpu_riscv::RiscvCpu;

/// Execution totals for one boot.
pub(crate) struct BootRun {
    pub(crate) steps: u64,
    pub(crate) idle_ticks: u64,
}

fn ns_per_tick() -> u64 {
    1_000_000_000 / TIMEBASE_HZ
}

fn advance_devices(timing: &TimingCoordinator, now_tick: u64) -> Result<bool, cli::CliError> {
    timing
        .advance_ticks(now_tick, ns_per_tick())
        .map(|advance| advance.events > 0)
        .map_err(|error| cli::CliError::runtime(format!("timing advance failed: {error}")))
}

fn next_device_tick(timing: &TimingCoordinator) -> Option<u64> {
    timing.next_event_ns().map(|ns| ns.div_ceil(ns_per_tick()))
}

/// Run one boot of the assembled root machine.
pub(crate) fn run_boot(
    cfg: &RootConfig<'_>,
    rt: &mut RootRuntime<'_>,
    machine: &mut RootMachine,
    timeline_output: Option<&report::timeline::TimelineOutput>,
) -> Result<BootRun, cli::CliError> {
    let interactive = cfg.interactive;
    let max_steps = cfg.max_steps;
    let mttcg_active = cfg.mttcg_active;
    let mttcg = &cfg.mttcg;
    let jit_disabled = cfg.jit_disabled;
    let frame_limit = cfg.frame_limit;
    let num_harts = cfg.num_harts;
    let no_init_early_stop = cfg.no_init_early_stop;
    let manifest_dir = cfg.manifest_dir.as_path();
    let mem_dumps = &cfg.mem_dumps;
    let mem_bin_dumps = &cfg.mem_bin_dumps;

    let RootRuntime {
        boundaries,
        power,
        child_scopes,
        active_children,
        child_logs,
        hooks,
        console,
        all_output,
        child_stop_completed,
        timeline_base_ns,
        dump_dram,
        dump_base,
        reboots,
        ..
    } = rt;
    let ConsoleState {
        console_out,
        aux_console_out,
        uart_input,
        aux_uart_input,
        uart_input_at,
        aux_input_at,
        timed_uart_inputs,
        timed_aux_inputs,
        child_uart_inputs,
        child_stop_markers,
        dump_at_ticks,
        ..
    } = console;
    let RootMachine {
        cpus,
        clint,
        plic,
        uart,
        aux_uart,
        boot_stop,
        child_machines,
        poll_units,
        slot_service,
        timing,
        kpu_unit,
        metrics_units,
        mttcg_mode,
        ..
    } = machine;
    let timing: &Arc<TimingCoordinator> = timing;
    let mode = *mttcg_mode;

    if !interactive {
        if *reboots == 0 {
            info!(target: "boot", "Booting... (max {} steps)", max_steps);
        } else {
            info!(target: "boot", "Rebooting... (max {} steps)", max_steps);
        }
    }

    let mut boot_steps = 0u64;
    let mut boot_idle_ticks = 0u64;

    if mttcg_active {
        // The scheduler's free-running scope needs 'static hooks: capture
        // owned handles for the device/input polls.
        let poll_units_owned: Vec<Arc<Mutex<Box<dyn Unit>>>> = poll_units.to_vec();
        let poll_io: Option<Box<dyn Fn()>> = if poll_units_owned.is_empty() {
            None
        } else {
            let units = poll_units_owned.clone();
            Some(Box::new(move || {
                for unit in &units {
                    if let Ok(guard) = unit.lock() {
                        guard.poll_host();
                    }
                }
            }))
        };
        let device_error = Arc::new(Mutex::new(None));
        let device_timing = Arc::clone(timing);
        let device_clint = Arc::clone(&*clint);
        let device_error_slot = Arc::clone(&device_error);
        let device_poll = move || {
            if let Err(error) = advance_devices(&device_timing, device_clint.mtime()) {
                let mut slot = device_error_slot.lock().expect("device error slot");
                if slot.is_none() {
                    *slot = Some(error);
                }
            }
        };
        let device_timing_next = Arc::clone(timing);
        let device_next = move || next_device_tick(&device_timing_next);
        // The root machine runs as a free-running MTTCG scope on the generic
        // scheduler: the engine consumes the step budget (or runs until the
        // guest stops), and the scheduler hands the concrete harts back
        // through the scope spec.
        let (harts, platform) = mttcg::prepare_harts_and_platform(
            cpus,
            Arc::clone(&*clint),
            Arc::clone(&*plic),
            Arc::clone(&*uart),
        );
        let mut scheduler = rhetsim_runtime::Scheduler::new(1_000_000);
        scheduler.attach_free_running(
            0,
            rhetsim_runtime::FreeRunningScope {
                harts,
                platform,
                config: rhetsim_runtime::MttcgConfig {
                    enabled: mttcg.enabled,
                    mode: mttcg.mode,
                    clock: mttcg.clock,
                    slice: mttcg.slice,
                },
                mode,
                tuning: rhetsim_runtime::mttcg::MttcgTuning {
                    timebase_hz: TIMEBASE_HZ,
                    idle_slice_ticks: IDLE_SLICE_TICKS,
                    idle_batch_jump: IDLE_BATCH_JUMP,
                    idle_horizon_ticks: IDLE_HORIZON_TICKS,
                    idle_batch_rounds: IDLE_BATCH_ROUNDS,
                    init_marker: INIT_OK_MARKER.to_vec(),
                    early_stop_on_init: true,
                },
                stop: Arc::clone(&*boot_stop),
                max_steps,
                interactive,
                console_out: console_out.take(),
                all_output: Vec::new(),
                poll_io,
                device_poll: Some(Box::new(device_poll)),
                device_next_event: Some(Box::new(device_next)),
                timeline: timeline_output.map(|output| Arc::clone(&output.handle)),
                last_stats: None,
            },
        );
        scheduler
            .start_scope(0)
            .map_err(|error| cli::CliError::runtime(format!("MTTCG failed: {error}")))?;
        scheduler
            .run_default(1_000_000)
            .map_err(|error| cli::CliError::runtime(format!("MTTCG failed: {error}")))?;
        let spec = scheduler
            .take_free_running(0)
            .expect("free-running scope attached above");
        *console_out = spec.console_out;
        all_output.extend_from_slice(&spec.all_output);
        let restored: Vec<RiscvCpu> = spec
            .harts
            .into_iter()
            .map(|hart| {
                let boxed = hart.into_any();
                let downcast = boxed
                    .downcast::<mttcg::RiscvMttcgHart>()
                    .expect("scheduler returned a non-RISC-V hart");
                downcast.cpu
            })
            .collect();
        *cpus = restored;
        let stats = spec
            .last_stats
            .ok_or_else(|| cli::CliError::runtime("MTTCG engine produced no stats"))?;
        if let Some(error) = Arc::try_unwrap(device_error)
            .ok()
            .and_then(|mutex| mutex.into_inner().ok())
            .flatten()
        {
            return Err(error);
        }
        boot_steps = stats.steps;
        boot_idle_ticks = stats.idle_ticks;
    } else {
        let batch = 10_000u64;
        let mut idle_rounds = 0u64;
        let mut next_progress = 10_000_000u64;
        let mut idle_batches = 0u32;
        let output_base = all_output.len();
        let mut last_uart_len = all_output.len();
        let mut uart_input_sent = false;
        let mut aux_input_sent = false;
        let mut timed_uart_sent = vec![false; timed_uart_inputs.len()];
        let mut timed_aux_sent = vec![false; timed_aux_inputs.len()];
        let mut dump_done = false;
        let mut child_input_sent = vec![false; child_uart_inputs.len()];
        let mut child_marker_seen = vec![false; child_stop_markers.len()];
        let mut child_tails: Vec<Vec<u8>> = vec![Vec::new(); child_machines.len()];
        let child_tail_len = child_stop_markers
            .iter()
            .map(|(_, marker)| marker.len())
            .max()
            .unwrap_or(0)
            .max(64);

        while cpus.iter().any(|c| !c.is_halted())
            && boot_steps < max_steps
            && !boot_stop.load(Ordering::Relaxed)
        {
            if let Some(service) = slot_service.as_mut() {
                if service.service(clint.mtime()) {
                    for cpu in cpus.iter_mut() {
                        if !cpu.is_halted() {
                            let _ = cpu.wake_from_wfi();
                        }
                    }
                }
            }
            boot::power::service_power_requests(
                boundaries.as_mut_slice(),
                power,
                active_children.as_slice(),
                child_machines.as_mut_slice(),
                child_scopes.as_mut_slice(),
                manifest_dir,
                !jit_disabled,
            );
            // Complete any modeled acceleration job whose deadline has
            // arrived before the stop hook reads jobs().
            if advance_devices(timing, clint.mtime())? {
                for cpu in cpus.iter_mut() {
                    if !cpu.is_halted() {
                        let _ = cpu.wake_from_wfi();
                    }
                }
            }
            // Platform stop hooks (media frame limits and completion
            // markers) are policy owned by the machine profile.
            if frame_limit.is_some() {
                let frames = crate::boot::root::sum_unit_metric(metrics_units, "frames");
                let kpu_jobs = kpu_unit.as_ref().map(|kpu| kpu.jobs()).unwrap_or(0);
                if let Some(stop) = hooks.before_exec(&mut profiles::BeforeExec {
                    steps: boot_steps,
                    frames,
                    kpu_jobs,
                    output: all_output.as_slice(),
                    stop: boot_stop,
                }) {
                    info!(target: "boot", "{}", stop.message);
                    boot_stop.store(true, Ordering::Relaxed);
                }
            }

            // Scripted UART input becomes visible once virtual time passes
            // the requested delay; the bytes stay queued in the UART RX FIFO
            // until the guest reads them.
            let now = clint.mtime();
            if let Some(bytes) = uart_input.as_deref() {
                if !uart_input_sent && now >= *uart_input_at {
                    uart.push_input(bytes);
                    uart_input_sent = true;
                }
            }
            if let Some(bytes) = aux_uart_input.as_deref() {
                if !aux_input_sent && now >= *aux_input_at {
                    if let Some(aux) = aux_uart.as_ref() {
                        aux.push_input(bytes);
                    }
                    aux_input_sent = true;
                }
            }
            for (index, (at, bytes)) in timed_uart_inputs.iter().enumerate() {
                if !timed_uart_sent[index] && now >= *at {
                    uart.push_input(bytes);
                    timed_uart_sent[index] = true;
                }
            }
            if let Some(aux) = aux_uart.as_ref() {
                for (index, (at, bytes)) in timed_aux_inputs.iter().enumerate() {
                    if !timed_aux_sent[index] && now >= *at {
                        aux.push_input(bytes);
                        timed_aux_sent[index] = true;
                    }
                }
            }
            for (index, (child, at, bytes)) in child_uart_inputs.iter().enumerate() {
                if child_input_sent[index] || now < *at {
                    continue;
                }
                let Some(machine) = child_machines
                    .get_mut(*child)
                    .and_then(|machine| machine.as_mut())
                else {
                    // A powered-off child keeps the chunk pending until On.
                    continue;
                };
                machine.uart.push_input(bytes);
                child_input_sent[index] = true;
            }
            if !dump_done {
                if let Some(at) = *dump_at_ticks {
                    if now >= at {
                        if let Some(dram) = dump_dram.as_ref() {
                            dump_guest_memory(dram.as_ref(), *dump_base, mem_dumps);
                            dump_guest_memory_bin(dram.as_ref(), *dump_base, mem_bin_dumps);
                        }
                        dump_done = true;
                    }
                }
            }
            // Parked harts must not execute the guest idle loop. When every
            // non-halted hart is parked, advance virtual time to the next timer
            // deadline (paced to real time interactively) or wait for input.
            let root_idle = cpus
                .iter()
                .all(|c| c.is_halted() || c.is_waiting_for_interrupt());
            let child_idle = child_machines.iter().all(|machine| match machine {
                None => true,
                Some(machine) => {
                    !child_scope_runs(child_scopes.as_slice(), machine.scope) || machine.is_idle()
                }
            });
            let all_idle = root_idle && child_idle;
            let mut tick_time = true;
            if all_idle {
                let mtime_before = clint.mtime();
                let mut idle_deadline = next_device_tick(timing);
                if let Some(at) = slot_service
                    .as_ref()
                    .and_then(|service| service.next_action_tick())
                {
                    if at > mtime_before {
                        idle_deadline = Some(idle_deadline.map_or(at, |current| current.min(at)));
                    }
                }
                for machine in child_machines.iter().flatten() {
                    if !child_scope_runs(child_scopes.as_slice(), machine.scope) {
                        continue;
                    }
                    if let Some(delta) = machine.next_timer_delta() {
                        let deadline = mtime_before.saturating_add(delta);
                        idle_deadline =
                            Some(idle_deadline.map_or(deadline, |current| current.min(deadline)));
                    }
                }
                // Do not jump past a pending child UART input in batch mode.
                for (index, (child, at, _)) in child_uart_inputs.iter().enumerate() {
                    if child_input_sent[index] || *at <= mtime_before {
                        continue;
                    }
                    if child_machines
                        .get(*child)
                        .is_none_or(|machine| machine.is_none())
                    {
                        continue;
                    }
                    idle_deadline = Some(idle_deadline.map_or(*at, |current| current.min(*at)));
                }
                let outcome = idle_wait(clint, cpus.as_mut_slice(), interactive, idle_deadline);
                let mtime_after = clint.mtime();
                let idle_delta = mtime_after - mtime_before;
                for machine in child_machines.iter_mut().flatten() {
                    machine.tick(idle_delta);
                    machine.wake_idle_harts(idle_delta);
                }
                if advance_devices(timing, mtime_after)? {
                    for cpu in cpus.iter_mut() {
                        if !cpu.is_halted() {
                            let _ = cpu.wake_from_wfi();
                        }
                    }
                }
                boot_idle_ticks += mtime_after - mtime_before;
                if mtime_after > mtime_before {
                    report::timeline::record(
                        timeline_output,
                        timeline_base_ns.saturating_add(clint_ticks_to_ns(mtime_after)),
                        rhetsim_core::time::ClockDomain::Sim,
                        "boot.idle_advance",
                        format!(
                            "from_ns={} to_ns={} ticks={}",
                            clint_ticks_to_ns(mtime_before),
                            clint_ticks_to_ns(mtime_after),
                            mtime_after - mtime_before
                        ),
                    );
                }
                match outcome {
                    IdleOutcome::Woke => {
                        // When idle_wait advanced time to the wake event, do not
                        // tick again or a newly armed timer deadline could be
                        // skipped into the past. A wake from an interrupt that
                        // was already pending (mtime unchanged) must still let
                        // virtual time advance: a parked hart that cannot take
                        // the interrupt would otherwise freeze the clock.
                        tick_time = mtime_after == mtime_before;
                    }
                    IdleOutcome::Continue => {
                        idle_rounds += 1;
                        if !interactive && idle_rounds > IDLE_BATCH_ROUNDS {
                            warn!(target: "boot", "all harts idle with no reachable timer; stopping");
                            break;
                        }
                        continue;
                    }
                    IdleOutcome::NoSource => {
                        // WFI is architecturally allowed to be a NOP.
                        for cpu in cpus.iter_mut() {
                            cpu.resume_from_wfi();
                        }
                    }
                }
            }

            let mut step = batch;
            if tick_time {
                if let Some(deadline) = next_device_tick(timing) {
                    let now = clint.mtime();
                    step = step.min(deadline.saturating_sub(now).max(1));
                }
                clint.tick(step);
                if advance_devices(timing, clint.mtime())? {
                    for cpu in cpus.iter_mut() {
                        if !cpu.is_halted() {
                            let _ = cpu.wake_from_wfi();
                        }
                    }
                }
                for cpu in cpus.iter_mut() {
                    if !cpu.is_halted() && cpu.is_waiting_for_interrupt() {
                        // Time passes for a parked hart; its timer may now fire.
                        cpu.advance_idle_time(step);
                        cpu.wake_from_wfi();
                    }
                }
                for machine in child_machines.iter_mut().flatten() {
                    machine.tick(step);
                    machine.wake_idle_harts(step);
                }
            }

            let mut iter_steps = 0u64;
            for cpu in cpus.iter_mut() {
                if cpu.is_halted() || cpu.is_waiting_for_interrupt() {
                    continue;
                }
                iter_steps += cpu.exec(step).unwrap();
            }
            for machine in child_machines.iter_mut().flatten() {
                if !child_scope_runs(child_scopes.as_slice(), machine.scope) {
                    continue;
                }
                match machine.exec(step) {
                    Ok(retired) => iter_steps += retired,
                    Err(error) => return Err(cli::CliError::runtime(error)),
                }
                machine.log_halt_if_needed();
            }
            boot_steps += iter_steps;
            idle_rounds = 0;

            for unit in poll_units.iter() {
                if let Ok(guard) = unit.lock() {
                    guard.poll_host();
                }
            }

            if !interactive {
                let out = uart.take_output();
                if !out.is_empty() {
                    if let Some(writer) = console_out.as_mut() {
                        writer.write_all(&out).map_err(|e| {
                            cli::CliError::runtime(format!("Failed to write UART output: {e}"))
                        })?;
                        let _ = writer.flush();
                    }
                    all_output.extend_from_slice(&out);
                }
            }
            let mut aux_chunk = Vec::new();
            if let (Some(aux), Some(writer)) = (aux_uart.as_ref(), aux_console_out.as_mut()) {
                aux_chunk = aux.take_output();
                if !aux_chunk.is_empty() {
                    writer.write_all(&aux_chunk).map_err(|e| {
                        cli::CliError::runtime(format!("Failed to write aux UART output: {e}"))
                    })?;
                    let _ = writer.flush();
                }
            }
            if let Some(stop) = hooks.after_uart(&mut profiles::AfterUart {
                steps: boot_steps,
                output: all_output.as_slice(),
                aux_output: &aux_chunk,
                devices_idle: timing.next_event_ns().is_none(),
                stop: boot_stop,
            }) {
                info!(target: "boot", "{}", stop.message);
                boot_stop.store(true, Ordering::Relaxed);
            }
            for (index, machine) in child_machines.iter_mut().enumerate() {
                let Some(machine) = machine.as_mut() else {
                    continue;
                };
                let out = machine.drain_uart();
                if out.is_empty() {
                    continue;
                }
                if let Some(Some(file)) = child_logs.get_mut(index) {
                    file.write_all(&out).map_err(|error| {
                        cli::CliError::runtime(format!(
                            "Failed to write child UART output: {error}"
                        ))
                    })?;
                    let _ = file.flush();
                }
                if child_stop_markers.is_empty() {
                    continue;
                }
                let tail = &mut child_tails[index];
                tail.extend_from_slice(&out);
                for (marker_index, (child, marker)) in child_stop_markers.iter().enumerate() {
                    if *child != index || child_marker_seen[marker_index] {
                        continue;
                    }
                    if tail_has_marker_line(tail, marker) {
                        child_marker_seen[marker_index] = true;
                        info!(
                            target: "boot",
                            "child '{}' marker '{}' reached",
                            machine.path.as_str(),
                            String::from_utf8_lossy(marker)
                        );
                    }
                }
                if tail.len() > child_tail_len {
                    let excess = tail.len() - child_tail_len;
                    tail.drain(..excess);
                }
            }
            if !child_stop_markers.is_empty()
                && !*child_stop_completed
                && child_marker_seen.iter().all(|seen| *seen)
            {
                *child_stop_completed = true;
                info!(
                    target: "boot",
                    "child stop marker(s) reached; stopping (steps={boot_steps})"
                );
                boot_stop.store(true, Ordering::Relaxed);
            }
            if !interactive
                && child_stop_markers.is_empty()
                && !no_init_early_stop
                && all_output[output_base..]
                    .windows(INIT_OK_MARKER.len())
                    .any(|w| w == INIT_OK_MARKER)
            {
                info!(target: "boot", "initramfs /init reached; stopping early");
                break;
            }

            if !interactive {
                if boot_steps >= next_progress {
                    let cpu0 = &mut cpus[0];
                    cpu0.sync_interrupts();
                    debug!(target: "boot", steps = boot_steps, harts = num_harts,
                    pc = format_args!("0x{:X}", cpu0.pc()),
                    mode = cpu0.priv_mode(), uart_bytes = all_output.len(),
                    mip = format_args!("0x{:X}", cpu0.csr().mip),
                    mie = format_args!("0x{:X}", cpu0.csr().mie),
                    mideleg = format_args!("0x{:X}", cpu0.csr().mideleg),
                    mcause = format_args!("0x{:X}", cpu0.csr().mcause),
                    mtime = clint.mtime(),
                    time = cpu0.time(),
                    sstc = cpu0.csr().sstc_active,
                    stimecmp = format_args!("0x{:X}", cpu0.csr().stimecmp),
                    timer_pending = clint.timer_pending(0),
                    "progress");
                    for (hart, cpu) in cpus.iter().enumerate().skip(1) {
                        debug!(target: "boot", hart,
                            pc = format_args!("0x{:X}", cpu.pc()),
                            mode = cpu.priv_mode(),
                            mip = format_args!("0x{:X}", cpu.csr().mip),
                            "hart state");
                    }
                    next_progress += 10_000_000;
                }

                // Only treat an M-mode hart as idle when it is actually
                // parked in WFI. OpenSBI can spend a long time scanning a
                // large FDT in M-mode without producing console output.
                if num_harts == 1
                    && all_output.len() > 1000
                    && cpus[0].priv_mode() == csr::PRV_M
                    && cpus[0].is_waiting_for_interrupt()
                    && all_output.len() == last_uart_len
                {
                    idle_batches += 1;
                    if idle_batches > 100 {
                        warn!(target: "boot", "CPU idle in M-mode for 100 idle polls, stopping.");
                        break;
                    }
                } else {
                    idle_batches = 0;
                }
                last_uart_len = all_output.len();
            }
        }
    }

    Ok(BootRun {
        steps: boot_steps,
        idle_ticks: boot_idle_ticks,
    })
}
