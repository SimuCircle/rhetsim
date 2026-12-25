//! Blocking platform run loop with scheduler setup and guest reboot handling.

use super::runtime::attach_platform_scopes;
use super::{
    apply_free_running_budget, BuiltPlatform, ExecuteError, ExecuteReport, RunOptions,
    RuntimeContext,
};
use rhetsim_core::checker::{CheckerMode, MemChecker};
use rhetsim_core::host::{ExitKind, ExitRequest};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{ClockDomain, HostTimeBridge, TimelineHandle};
use rhetsim_hotplug::{SlotCompletion, SlotSnapshot};
use rhetsim_kit::{ExecutionScopeState, ScopeId};
use rhetsim_realizer::Platform;
use rhetsim_runtime::{Scheduler, SimClock};
use std::sync::Arc;
use tracing::{info, warn};

pub(super) fn drain_platform_qos(platform: &Platform, timeline: Option<&TimelineHandle>) {
    let adapters: Vec<Arc<rhetsim_core::qos::TimedQosAdapter>> = platform
        .boundaries()
        .iter()
        .filter_map(|boundary| boundary.timed_qos())
        .collect();
    crate::qos_timing::drain_qos_completions(&adapters, timeline);
}

/// Realize and run a document, including scheduler setup and guest reboots.
///
/// `build` is called on every reboot and must return a fresh platform; the
/// entry layer provides the build closure (composition, adapters and
/// catalog). `on_checker` runs after every completed scheduler iteration so
/// the entry can report checker state.
pub fn execute<F>(
    options: &RunOptions,
    mut build: F,
    on_checker: &mut dyn FnMut(Option<&Arc<MemChecker>>),
) -> Result<ExecuteReport, ExecuteError>
where
    F: FnMut(CheckerMode, Option<TimelineHandle>) -> Result<BuiltPlatform, String>,
{
    let mut reboots = 0u64;
    let mut sim_now = 0u64;
    let mut total_steps = 0u64;
    let mut slot_initial: Option<Vec<SlotSnapshot>> = None;
    let mut slot_history: Vec<SlotCompletion> = Vec::new();
    loop {
        let mut built =
            build(options.checker_mode, options.timeline.clone()).map_err(ExecuteError::Build)?;
        apply_free_running_budget(&mut built, options);
        if built.hotplug.is_some() {
            if slot_initial.is_none() {
                slot_initial = built.hotplug_initial.clone();
            } else {
                built.hotplug_initial = slot_initial.clone();
            }
            if !slot_history.is_empty() {
                let mut merged = std::mem::take(&mut slot_history);
                merged.append(&mut built.hotplug_history);
                built.hotplug_history = merged;
            }
        }

        let always_on = built
            .platform
            .domains
            .iter()
            .filter(|domain| built.platform.is_always_on(&domain.path))
            .count();
        info!(
            target: "sched",
            "Power: {} domains, {} always_on, {} grants",
            built.platform.domains.len(),
            always_on,
            built.platform.power_grants().len()
        );

        if built.exec_units.is_empty() && built.free_running.is_empty() {
            info!(target: "sched", "No executable units found. Nothing to simulate.");
            return Ok(ExecuteReport {
                built,
                reboots,
                simulated_ns: sim_now,
                steps: total_steps,
                executed: false,
            });
        }

        let mut scheduler = Scheduler::with_clock(
            options.quantum_ns,
            SimClock::from_clock(built.clock.clone()),
        );
        if let Some(timeline) = &options.timeline {
            scheduler.attach_timeline(Arc::clone(timeline));
        }
        attach_platform_scopes(&mut scheduler, &built.platform);
        for scope in &mut built.scopes {
            if scheduler.scope_state(scope.id).is_none() {
                scheduler.add_scope(scope.id);
            }
            for unit in &scope.units {
                scheduler.add_unit_in_scope(scope.id, Arc::clone(unit));
            }
            for bus in std::mem::take(&mut scope.sync_buses) {
                scheduler.attach_sync_bus_in_scope(scope.id, bus);
            }
        }
        for (scope, spec) in std::mem::take(&mut built.free_running) {
            if scheduler.scope_state(scope).is_none() {
                scheduler.add_scope(scope);
            }
            scheduler.attach_free_running(scope, spec);
        }
        for (scope, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
            scheduler.attach_lifecycle(scope, lifecycle);
        }
        scheduler.set_now_ns(sim_now);
        let mut hooks = built.hooks.take();

        let scope_ids: Vec<ScopeId> = built.scopes.iter().map(|scope| scope.id).collect();
        info!(target: "sched", "Execution scopes: {}", built.scopes.len());
        info!(
            target: "sched",
            "Boundaries: {}",
            built.platform.boundaries().len()
        );
        for scope in &built.scopes {
            info!(
                target: "sched",
                "  [scope {}] mode={} units={} buses={}",
                scope.id,
                scope.mode.name(),
                scope.exec_units,
                scope.sync_buses.len()
            );
        }
        if let Some(hooks) = hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut built,
                scheduler: &mut scheduler,
            };
            hooks.start(&mut ctx).map_err(ExecuteError::StartScope)?;
        } else {
            for id in &scope_ids {
                match scheduler.scope_state(*id) {
                    Some(ExecutionScopeState::Created) => {
                        scheduler
                            .start_scope(*id)
                            .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
                    }
                    Some(ExecutionScopeState::Paused) => {
                        scheduler
                            .resume_scope(*id)
                            .map_err(|error| ExecuteError::StartScope(error.to_string()))?;
                    }
                    _ => {}
                }
            }
        }
        for (id, kind, _) in &built.exec_units {
            info!(target: "sched", "  [exec] {id} ({kind})");
        }

        info!(
            target: "sched",
            "Running simulation for {} ns (quantum={}ns, {} executable units)",
            options.run_time_ns,
            options.quantum_ns,
            built.exec_units.len()
        );

        let mut pending_exit: Option<ExitRequest> = None;
        if scheduler.has_free_running() {
            let mut slices = 0u64;
            let started_ns = scheduler.now_ns();
            let has_deterministic_units = built
                .scopes
                .iter()
                .any(|scope| scope.exec_units > 0 && !scheduler.is_free_running(scope.id));
            let time_limited =
                has_deterministic_units || options.free_running_max_steps == Some(u64::MAX);
            loop {
                if !scheduler.has_active_execution() {
                    break;
                }
                let elapsed = scheduler.now_ns().saturating_sub(started_ns);
                if time_limited && options.run_time_ns > 0 && elapsed >= options.run_time_ns {
                    break;
                }
                let now = scheduler.now_ns();
                if let Err(error) = built.platform.sync_boundaries(now) {
                    on_checker(built.checker.as_ref());
                    return Err(ExecuteError::Run(error.to_string()));
                }
                let mut budget = if time_limited && options.run_time_ns > 0 {
                    options
                        .run_time_ns
                        .saturating_sub(elapsed)
                        .max(1)
                        .min(options.quantum_ns.max(1))
                } else {
                    options.quantum_ns.max(1)
                };
                if let Some(next) = built.platform.next_boundary_event_ns() {
                    let cap = next.saturating_sub(now);
                    if cap > 0 && cap < budget {
                        budget = cap;
                    }
                }
                let result = if time_limited && options.run_time_ns > 0 {
                    let slice_steps = scheduler.free_running_steps_for_ns(budget);
                    scheduler.run_quantum_with_slice(budget, slice_steps)
                } else {
                    scheduler.run_quantum(budget)
                };
                if let Err(error) = result {
                    on_checker(built.checker.as_ref());
                    return Err(ExecuteError::Run(error.to_string()));
                }
                if let Err(error) = built.platform.sync_boundaries(scheduler.now_ns()) {
                    on_checker(built.checker.as_ref());
                    return Err(ExecuteError::Run(error.to_string()));
                }
                slices += 1;
                if let Some(hooks) = hooks.as_mut() {
                    let mut ctx = RuntimeContext {
                        built: &mut built,
                        scheduler: &mut scheduler,
                    };
                    if let Err(error) = hooks.after_quantum(&mut ctx) {
                        on_checker(built.checker.as_ref());
                        return Err(ExecuteError::Run(error));
                    }
                }
                let _ = built.hotplug_step();
                if pending_exit.is_none() {
                    pending_exit = built.take_exit_request();
                }
                if pending_exit.is_some() {
                    break;
                }
            }
            total_steps = total_steps.saturating_add(slices);
            info!(target: "sched", "Simulation complete:");
            info!(target: "sched", "  Slices executed: {slices}");
            info!(target: "sched", "  Total ns elapsed: {}", scheduler.now_ns().saturating_sub(sim_now));
        } else {
            let host_bridge = options
                .timeline
                .as_ref()
                .map(|_| HostTimeBridge::new(scheduler.now_ns()));
            let mut quanta = 0u64;
            let mut elapsed_ns = 0u64;
            let mut remaining = options.run_time_ns;
            while remaining > 0 {
                if pending_exit.is_none() {
                    pending_exit = built.take_exit_request();
                }
                if pending_exit.is_some() {
                    break;
                }
                let now = scheduler.now_ns();
                if let Err(error) = built.platform.sync_boundaries(now) {
                    on_checker(built.checker.as_ref());
                    return Err(ExecuteError::Run(error.to_string()));
                }
                let mut budget = remaining.min(options.quantum_ns.max(1));
                if let Some(next) = built.platform.next_boundary_event_ns() {
                    let cap = next.saturating_sub(now);
                    if cap > 0 && cap < budget {
                        budget = cap;
                    }
                }
                let result = scheduler.run_until(budget, options.quantum_ns, || {
                    if pending_exit.is_none() {
                        pending_exit = built.take_exit_request();
                    }
                    pending_exit.is_some()
                });
                match result {
                    Ok(stats) => {
                        quanta = quanta.saturating_add(stats.quanta_executed);
                        elapsed_ns = elapsed_ns.saturating_add(stats.total_ns_elapsed);
                    }
                    Err(error) => {
                        on_checker(built.checker.as_ref());
                        return Err(ExecuteError::Run(error.to_string()));
                    }
                }
                remaining = remaining.saturating_sub(budget);
                if let Err(error) = built.platform.sync_boundaries(scheduler.now_ns()) {
                    on_checker(built.checker.as_ref());
                    return Err(ExecuteError::Run(error.to_string()));
                }
                if let Some(hooks) = hooks.as_mut() {
                    let mut ctx = RuntimeContext {
                        built: &mut built,
                        scheduler: &mut scheduler,
                    };
                    if let Err(error) = hooks.after_quantum(&mut ctx) {
                        on_checker(built.checker.as_ref());
                        return Err(ExecuteError::Run(error));
                    }
                }
                let _ = built.hotplug_step();
                if pending_exit.is_none() {
                    pending_exit = built.take_exit_request();
                }
                if pending_exit.is_some() {
                    break;
                }
            }
            total_steps = total_steps.saturating_add(quanta);
            info!(target: "sched", "Simulation complete:");
            info!(target: "sched", "  Quanta executed: {quanta}");
            info!(target: "sched", "  Total ns elapsed: {elapsed_ns}");
            if let (Some(timeline), Some(bridge)) = (&options.timeline, &host_bridge) {
                let (host_ns, sim_ns) = bridge.observe();
                {
                    let mut timeline = timeline.lock_or_recover();
                    let _ = timeline.record_observed_domain_sample(
                        sim_ns,
                        ClockDomain::KvmHost,
                        sim_ns,
                        "kvm.host_sample",
                        format!("host_elapsed_ns={host_ns} sim_ns={sim_ns}"),
                    );
                }
            }
        }
        if let Err(error) = built.platform.sync_boundaries(scheduler.now_ns()) {
            on_checker(built.checker.as_ref());
            return Err(ExecuteError::Run(error.to_string()));
        }
        drain_platform_qos(&built.platform, options.timeline.as_ref());
        if let Some(hooks) = hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut built,
                scheduler: &mut scheduler,
            };
            if let Err(error) = hooks.finish(&mut ctx) {
                on_checker(built.checker.as_ref());
                return Err(ExecuteError::Run(error));
            }
        }
        on_checker(built.checker.as_ref());

        for id in &scope_ids {
            let _ = scheduler.stop_scope_preserving_state(*id);
        }
        let exit_request = pending_exit.or_else(|| built.take_exit_request());
        if let Some(ExitRequest {
            kind: ExitKind::Failure,
            code,
        }) = exit_request
        {
            return Err(ExecuteError::Run(match code {
                Some(code) => format!("guest reported failure (code {code})"),
                None => "guest reported failure".to_string(),
            }));
        }
        let reset = hooks
            .as_mut()
            .is_some_and(|hooks| hooks.reset_requested(&built))
            || matches!(
                exit_request,
                Some(ExitRequest {
                    kind: ExitKind::Reset,
                    ..
                })
            );
        sim_now = scheduler.now_ns();
        if !reset {
            return Ok(ExecuteReport {
                built,
                reboots,
                simulated_ns: sim_now,
                steps: total_steps,
                executed: true,
            });
        }
        if reboots >= options.max_reboots {
            warn!(
                target: "sched",
                "guest reset requested but --max-reboots ({}) is exhausted",
                options.max_reboots
            );
            return Ok(ExecuteReport {
                built,
                reboots,
                simulated_ns: sim_now,
                steps: total_steps,
                executed: true,
            });
        }
        reboots += 1;
        info!(
            target: "sched",
            "guest reset: rebooting ({reboots}/{})",
            options.max_reboots
        );
        if let Some(timeline) = &options.timeline {
            {
                let mut timeline = timeline.lock_or_recover();
                timeline.record(
                    scheduler.now_ns(),
                    ClockDomain::Sim,
                    "sched.reboot",
                    format!("reboot={reboots}/{}", options.max_reboots),
                );
            }
        }
        slot_initial = built.hotplug_initial.clone().or(slot_initial);
        slot_history = std::mem::take(&mut built.hotplug_history);
        drop(scheduler);
    }
}
