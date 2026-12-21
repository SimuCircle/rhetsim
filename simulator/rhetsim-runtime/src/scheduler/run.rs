//! Quantum-mode scheduler run loop and global pause controls.

use super::free_running::run_free_running_slice;
use super::{
    FreeRunningSliceResult, Scheduler, SchedulerState, SchedulerStats, FREE_RUNNING_SLICE_STEPS,
};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::sync::MutexExt;
use std::sync::atomic::Ordering;

impl Scheduler {
    /// Execute one quantum on every unit in a running scope.
    pub fn run_quantum(&mut self, quantum_ns: u64) -> RhetResult<SchedulerStats> {
        self.run_quantum_with_slice(quantum_ns, FREE_RUNNING_SLICE_STEPS)
    }

    /// Execute one quantum with an explicit free-running instruction slice.
    pub fn run_quantum_with_slice(
        &mut self,
        quantum_ns: u64,
        slice_steps: u64,
    ) -> RhetResult<SchedulerStats> {
        let quantum_ns = quantum_ns.max(1);
        let clock_before_ns = self.clock.now_ns();
        if !self.any_scope_running() {
            return Ok(SchedulerStats {
                units_count: self.units.len(),
                ..Default::default()
            });
        }
        self.state = SchedulerState::Running;
        let mut stats = SchedulerStats {
            units_count: self.units.len(),
            ..Default::default()
        };

        // Free-running scopes execute one bounded engine slice per quantum,
        // concurrently across scopes. Every slice returns the harts to its
        // spec, so the scheduler and platform hooks can inspect or power
        // cycle scopes between quanta.
        let executing: Vec<u32> = self
            .free_running
            .iter()
            .filter(|(scope, state)| !state.completed && self.scope_is_executing(**scope))
            .map(|(scope, _)| *scope)
            .collect();
        let mut first_error: Option<String> = None;
        if !executing.is_empty() {
            let results: Vec<FreeRunningSliceResult> = std::thread::scope(|threads| {
                let mut handles = Vec::new();
                for (scope, state) in self.free_running.iter_mut() {
                    if !executing.contains(scope) || state.completed {
                        continue;
                    }
                    let remaining = if state.spec.max_steps == 0 {
                        u64::MAX
                    } else {
                        state.spec.max_steps.saturating_sub(state.retired_steps)
                    };
                    let budget = slice_steps.max(1).min(remaining);
                    if budget == 0 {
                        state.completed = true;
                        continue;
                    }
                    let limit = state.reported_steps.saturating_add(budget);
                    if !state.logged_start {
                        state.logged_start = true;
                        tracing::info!(
                            target: "boot",
                            "MTTCG: {} free-running harts, mode={}, clock={}, slice={} instructions",
                            state.spec.platform.num_harts(),
                            state.spec.mode.as_str(),
                            state.spec.config.clock.as_str(),
                            state.spec.config.slice
                        );
                    }
                    let spec = &mut state.spec;
                    handles.push((
                        *scope,
                        limit,
                        threads.spawn(move || run_free_running_slice(spec, limit)),
                    ));
                }
                handles
                    .into_iter()
                    .map(|(scope, limit, handle)| (scope, limit, handle.join()))
                    .collect()
            });
            let mut machine_stop = false;
            for (scope, limit, joined) in results {
                let Some(state) = self.free_running.get_mut(&scope) else {
                    continue;
                };
                match joined {
                    Ok(Ok(stats)) => {
                        let reported = stats.steps;
                        let delta = reported.saturating_sub(state.reported_steps);
                        state.reported_steps = state.reported_steps.max(reported);
                        state.retired_steps = state.retired_steps.saturating_add(delta);
                        let stop_set = state.spec.stop.load(Ordering::Acquire);
                        let all_halted = !state.spec.harts.is_empty()
                            && state.spec.harts.iter().all(|hart| hart.is_halted());
                        let budget_spent = state.spec.max_steps != 0
                            && state.retired_steps >= state.spec.max_steps;
                        let reached_limit = reported >= limit;
                        if all_halted {
                            state.completed = true;
                        } else if stop_set || budget_spent {
                            state.completed = true;
                            machine_stop = true;
                        } else if stats.paused || reached_limit {
                            // Slice/idle budget reached; continue in the next
                            // quantum so platform hooks stay responsive.
                        } else {
                            // The engine returned early (init marker, no wake
                            // source, ...): the machine is done.
                            state.completed = true;
                            machine_stop = true;
                        }
                    }
                    Ok(Err(error)) => {
                        state.completed = true;
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                    Err(_) => {
                        state.completed = true;
                        if first_error.is_none() {
                            first_error = Some("free-running scope thread panicked".to_string());
                        }
                    }
                }
            }
            if machine_stop {
                for state in self.free_running.values_mut() {
                    state.spec.stop.store(true, Ordering::Release);
                    state.completed = true;
                }
            }
        }
        if let Some(error) = first_error {
            return Err(RhetError::Internal(error));
        }

        for scoped in &self.units {
            if !self.scope_is_executing(scoped.scope) {
                continue;
            }
            if self.free_running.contains_key(&scoped.scope) {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(backend) =
                unit.capability_mut::<rhetsim_kit::unit::ExecutionBackendCapability>()
            {
                let consumed = backend.exec(quantum_ns)?;
                stats.total_ns_elapsed += consumed;
            }
        }

        stats.quanta_executed = 1;
        if let Some(guest_ns) = self.free_running_guest_ns(&executing) {
            // Free-running scope time is the guest timer axis; keep the
            // authoritative SimClock on that axis so hooks, component clocks
            // and timeline events share one time source. A slice that made no
            // guest-timer progress (e.g. every hart parked on an external wake
            // source) still charges the quantum so run-time limits cannot
            // stall indefinitely.
            if guest_ns > clock_before_ns {
                self.clock.advance_to(guest_ns)?;
            } else {
                self.clock.advance_by(quantum_ns);
            }
        } else {
            self.clock.advance_by(quantum_ns);
        }
        self.record_observed(
            "scheduler.quantum",
            format!(
                "budget={} consumed={} now={}",
                quantum_ns,
                stats.total_ns_elapsed,
                self.now_ns()
            ),
        );
        Ok(stats)
    }

    /// Latest guest-timer time among the free-running scopes that executed
    /// this quantum, converted to nanoseconds on each scope's timebase.
    fn free_running_guest_ns(&self, executing: &[u32]) -> Option<u64> {
        if executing.is_empty() {
            return None;
        }
        self.free_running
            .iter()
            .filter(|(scope, _)| executing.contains(scope))
            .map(|(_, state)| state.spec.tuning.ticks_to_ns(state.spec.platform.mtime()))
            .max()
    }

    /// Run the simulation for `total_ns`.
    pub fn run(&mut self, total_ns: u64, quantum_ns: u64) -> RhetResult<SchedulerStats> {
        self.run_until(total_ns, quantum_ns, || false)
    }

    /// Run the simulation for `total_ns`, stopping early when `stop` returns
    /// true.
    pub fn run_until<F>(
        &mut self,
        total_ns: u64,
        quantum_ns: u64,
        mut stop: F,
    ) -> RhetResult<SchedulerStats>
    where
        F: FnMut() -> bool,
    {
        let quantum_ns = quantum_ns.max(1);
        if !self.any_scope_running() {
            self.record_observed(
                "scheduler.start",
                format!("mode=idle total_ns={} quantum_ns={}", total_ns, quantum_ns),
            );
            let stats = SchedulerStats {
                units_count: self.units.len(),
                ..Default::default()
            };
            self.record_observed("scheduler.stop", "mode=idle elapsed=0 quanta=0".to_string());
            return Ok(stats);
        }

        let bus_timed = if self.free_running.is_empty() {
            self.any_clocked_bus_timed()
        } else {
            false
        };
        let timed = bus_timed
            || if self.free_running.is_empty() {
                self.has_timed_units()?
            } else {
                false
            };
        let mode = if timed { "event" } else { "quantum" };
        self.record_observed(
            "scheduler.start",
            format!(
                "mode={} total_ns={} quantum_ns={} units={} now={}",
                mode,
                total_ns,
                quantum_ns,
                self.units.len(),
                self.now_ns()
            ),
        );

        let result = if timed {
            self.ensure_auto_buses(quantum_ns)
                .and_then(|()| self.run_event_driven(total_ns, quantum_ns, &mut stop))
        } else {
            self.run_quantum_loop(total_ns, quantum_ns, &mut stop)
        };

        match &result {
            Ok(stats) => self.record_observed(
                "scheduler.stop",
                format!(
                    "mode={} elapsed={} quanta={} now={}",
                    mode,
                    stats.total_ns_elapsed,
                    stats.quanta_executed,
                    self.now_ns()
                ),
            ),
            Err(error) => {
                self.record_observed("scheduler.error", format!("mode={mode} error={error}"))
            }
        }
        result
    }

    /// Run using the default quantum configured at construction.
    pub fn run_default(&mut self, total_ns: u64) -> RhetResult<SchedulerStats> {
        self.run(total_ns, self.quantum_ns)
    }

    pub fn pause(&mut self) {
        self.state = SchedulerState::Paused;
    }

    /// Clear a global pause.
    pub fn resume(&mut self) {
        if self.state == SchedulerState::Paused {
            self.state = SchedulerState::Idle;
        }
    }

    pub fn stop(&mut self) {
        self.state = SchedulerState::Terminated;
    }

    fn run_quantum_loop<F>(
        &mut self,
        total_ns: u64,
        quantum_ns: u64,
        stop: &mut F,
    ) -> RhetResult<SchedulerStats>
    where
        F: FnMut() -> bool,
    {
        let quantum_ns = quantum_ns.max(1);
        let mut aggregate = SchedulerStats {
            units_count: self.units.len(),
            ..Default::default()
        };
        let mut remaining = total_ns;

        while remaining > 0 {
            if self.state == SchedulerState::Terminated || stop() {
                break;
            }
            let budget = remaining.min(quantum_ns);
            let step = self.run_quantum(budget)?;
            aggregate.total_ns_elapsed += step.total_ns_elapsed;
            aggregate.quanta_executed += 1;
            remaining = remaining.saturating_sub(budget);
        }

        self.state = SchedulerState::Idle;
        Ok(aggregate)
    }
}
