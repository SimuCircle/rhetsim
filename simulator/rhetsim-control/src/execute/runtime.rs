//! Scheduler-backed session runtime for incremental execution.

use super::run::drain_platform_qos;
use super::{
    apply_free_running_budget, BuiltPlatform, RunOptions, RuntimeContext, SchedulerRuntime,
};
use crate::checker::CheckerBundle;
use crate::metrics::{collect_metrics, MetricsBundle};
use crate::session::{DomainSummary, RuntimeSummary, ScopeSummary, SessionRuntime};
use rhetsim_core::checker::Checker;
use rhetsim_core::host::{ExitKind, ExitRequest};
use rhetsim_hotplug::{
    HotplugController, HotplugSnapshot, SlotCompletion, SlotRequest, SlotSubmit,
};
use rhetsim_kit::ExecutionScopeState;
use rhetsim_realizer::Platform;
use rhetsim_runtime::{Scheduler, SimClock};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Register the platform's authoritative execution scope handles on a
/// scheduler. Scope lifecycle state then has one owner: the ExecutionScope.
pub(super) fn attach_platform_scopes(scheduler: &mut Scheduler, platform: &Platform) {
    let scopes: Vec<_> = platform.scopes().to_vec();
    for scope in scopes {
        scheduler.add_execution_scope(scope);
    }
}

impl SchedulerRuntime {
    /// Set up the scheduler for `built`, starting from `sim_now`.
    pub fn new(mut built: BuiltPlatform, options: &RunOptions, sim_now: u64) -> Self {
        apply_free_running_budget(&mut built, options);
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
        let hooks = built.hooks.take();
        scheduler.set_now_ns(sim_now);
        let scope_ids = built.scopes.iter().map(|scope| scope.id).collect();
        Self {
            built,
            scheduler,
            scope_ids,
            started: false,
            finished: false,
            deferred_exit: None,
            hooks,
        }
    }

    /// The realized platform.
    pub fn built(&self) -> &BuiltPlatform {
        &self.built
    }

    /// Mutable access to the realized platform.
    pub fn built_mut(&mut self) -> &mut BuiltPlatform {
        &mut self.built
    }

    /// The scheduler driving the platform.
    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// Consume the runtime, returning the realized platform.
    pub fn into_built(self) -> BuiltPlatform {
        self.built
    }
}

impl SessionRuntime for SchedulerRuntime {
    fn start(&mut self) -> Result<(), String> {
        if !self.started {
            if let Some(hooks) = self.hooks.as_mut() {
                let mut ctx = RuntimeContext {
                    built: &mut self.built,
                    scheduler: &mut self.scheduler,
                };
                hooks.start(&mut ctx)?;
            } else {
                let scope_ids = self.scope_ids.clone();
                for id in scope_ids {
                    match self.scheduler.scope_state(id) {
                        Some(ExecutionScopeState::Created) => {
                            self.scheduler
                                .start_scope(id)
                                .map_err(|error| format!("start scope {id}: {error}"))?;
                        }
                        Some(ExecutionScopeState::Paused) => {
                            self.scheduler
                                .resume_scope(id)
                                .map_err(|error| format!("resume scope {id}: {error}"))?;
                        }
                        _ => {}
                    }
                }
            }
            self.started = true;
        } else {
            let scope_ids = self.scope_ids.clone();
            for id in scope_ids {
                match self.scheduler.scope_state(id) {
                    Some(ExecutionScopeState::Paused) => {
                        self.scheduler
                            .resume_scope(id)
                            .map_err(|error| format!("resume scope {id}: {error}"))?;
                    }
                    Some(ExecutionScopeState::Created) => {
                        self.scheduler
                            .start_scope(id)
                            .map_err(|error| format!("start scope {id}: {error}"))?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.started {
            let scope_ids = self.scope_ids.clone();
            for id in scope_ids {
                if self.scheduler.scope_state(id) == Some(ExecutionScopeState::Running) {
                    self.scheduler
                        .pause_scope(id)
                        .map_err(|error| format!("pause scope {id}: {error}"))?;
                }
            }
        }
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, String> {
        let before = self.scheduler.now_ns();
        self.built
            .platform
            .sync_boundaries(before)
            .map_err(|error| error.to_string())?;
        let mut effective_budget = budget_ns;
        if let Some(next) = self.built.platform.next_boundary_event_ns() {
            let cap = next.saturating_sub(before);
            if cap > 0 && cap < effective_budget {
                effective_budget = cap;
            }
        }
        if self.scheduler.has_free_running() {
            if self.scheduler.has_active_execution() {
                let budget = effective_budget.max(1);
                let slice_steps = self.scheduler.free_running_steps_for_ns(budget);
                self.scheduler
                    .run_quantum_with_slice(budget, slice_steps)
                    .map_err(|error| error.to_string())?;
            }
        } else {
            self.scheduler
                .run_default(effective_budget)
                .map_err(|error| error.to_string())?;
        }
        self.built
            .platform
            .sync_boundaries(self.scheduler.now_ns())
            .map_err(|error| error.to_string())?;
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut self.built,
                scheduler: &mut self.scheduler,
            };
            hooks.after_quantum(&mut ctx)?;
        }
        drain_platform_qos(&self.built.platform, self.scheduler.timeline());
        Ok(self.scheduler.now_ns().saturating_sub(before))
    }

    fn now_ns(&self) -> u64 {
        self.scheduler.now_ns()
    }

    fn reset_requested(&mut self) -> bool {
        if let Some(hooks) = self.hooks.as_mut() {
            if hooks.reset_requested(&self.built) {
                return true;
            }
        }
        if self
            .deferred_exit
            .as_ref()
            .is_some_and(|request| request.kind == ExitKind::Reset)
        {
            self.deferred_exit = None;
            return true;
        }
        if let Some(request) = self.built.take_exit_request() {
            if request.kind == ExitKind::Reset {
                return true;
            }
            self.deferred_exit = Some(request);
        }
        false
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut self.built,
                scheduler: &mut self.scheduler,
            };
            hooks.finish(&mut ctx)?;
        }
        Ok(())
    }

    fn take_exit_request(&mut self) -> Option<ExitRequest> {
        if let Some(request) = self.deferred_exit.take() {
            return Some(request);
        }
        let from_hooks = self
            .hooks
            .as_mut()
            .and_then(|hooks| hooks.take_exit_request());
        from_hooks.or_else(|| self.built.take_exit_request())
    }

    fn request_guest_poweroff(&mut self) -> Result<bool, String> {
        if self.deferred_exit.is_some() {
            return Ok(true);
        }
        if let Some(request) = self
            .hooks
            .as_mut()
            .and_then(|hooks| hooks.take_exit_request())
            .or_else(|| self.built.take_exit_request())
        {
            // Preserve the one-shot request until the caller consumes it via
            // take_exit_request after entering the shutdown wait path.
            self.deferred_exit = Some(request);
            return Ok(true);
        }
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built: &mut self.built,
                scheduler: &mut self.scheduler,
            };
            return hooks.request_guest_poweroff(&mut ctx);
        }
        Ok(false)
    }

    fn metrics_snapshot(&self) -> Option<MetricsBundle> {
        Some(collect_metrics(
            &self.built.platform,
            &self.built.unit_models,
        ))
    }

    fn checker_snapshot(&self) -> Option<CheckerBundle> {
        let violations = self
            .built
            .checker
            .as_ref()
            .map(|checker| checker.violations())
            .unwrap_or_default();
        Some(CheckerBundle::from_violations(
            self.built.checker_mode,
            violations,
        ))
    }

    fn boundary_evidence(&self) -> Option<serde_json::Value> {
        let records = self.built.platform.boundary_evidence();
        (!records.is_empty()).then_some(serde_json::Value::Array(records))
    }

    fn hotplug_submit(&mut self, request: SlotRequest) -> Result<SlotSubmit, String> {
        let controller = self
            .built
            .hotplug
            .as_mut()
            .ok_or_else(|| "no hotplug slots are declared by this manifest".to_string())?;
        Ok(controller.submit(request))
    }

    fn hotplug_step(&mut self) -> Vec<SlotCompletion> {
        self.built.hotplug_step()
    }

    fn hotplug_snapshot(&self) -> Option<HotplugSnapshot> {
        self.built.hotplug.as_ref().map(HotplugController::snapshot)
    }

    fn live_unit_kinds(&self) -> Option<BTreeMap<String, usize>> {
        Some(self.built.live_unit_kinds())
    }

    fn summary(&self) -> Option<RuntimeSummary> {
        let domains = self
            .built
            .platform
            .domains
            .iter()
            .map(|domain| DomainSummary {
                path: domain.path.as_str().to_string(),
                units: domain.units.inner().all_units().len(),
            })
            .collect();
        let units = self
            .built
            .platform
            .domains
            .iter()
            .map(|domain| domain.units.inner().all_units().len())
            .sum();
        let scopes = self
            .built
            .scopes
            .iter()
            .map(|scope| ScopeSummary {
                id: scope.id,
                mode: scope.mode.name().to_string(),
                units: scope.units.len(),
                exec_units: scope.exec_units,
            })
            .collect();
        Some(RuntimeSummary {
            domains,
            units,
            executable_units: self.built.exec_units.len(),
            scopes,
            boundaries: self.built.platform.boundaries().len(),
        })
    }
}
