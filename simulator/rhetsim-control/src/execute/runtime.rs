//! Scheduler-backed session runtime for incremental execution.

use super::scheduler::{drain_platform_qos, SchedulerCore};
use super::{apply_free_running_budget, BuiltPlatform, RunOptions, SchedulerRuntime};
use crate::checker::CheckerBundle;
use crate::metrics::{collect_metrics, MetricsBundle};
use crate::session::{DomainSummary, RuntimeSummary, ScopeSummary, SessionRuntime};
use rhetsim_core::checker::Checker;
use rhetsim_core::error::{OrchestrationError, OrchestrationResult};
use rhetsim_core::host::{ExitKind, ExitRequest};
use rhetsim_hotplug::{
    HotplugController, HotplugSnapshot, SlotCompletion, SlotRequest, SlotSubmit,
};
use std::collections::BTreeMap;

impl SchedulerRuntime {
    /// Set up the scheduler for `built`, starting from `sim_now`.
    pub fn new(mut built: BuiltPlatform, options: &RunOptions, sim_now: u64) -> Self {
        apply_free_running_budget(&mut built, options);
        let core = SchedulerCore::new(&mut built, options, sim_now);
        Self {
            built,
            core,
            started: false,
            finished: false,
            deferred_exit: None,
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
    pub fn scheduler(&self) -> &rhetsim_runtime::Scheduler {
        &self.core.scheduler
    }

    /// Consume the runtime, returning the realized platform.
    pub fn into_built(self) -> BuiltPlatform {
        self.built
    }
}

impl SessionRuntime for SchedulerRuntime {
    fn start(&mut self) -> OrchestrationResult<()> {
        if !self.started {
            self.core.start(&mut self.built)?;
            self.started = true;
        } else {
            self.core.resume_scopes()?;
        }
        Ok(())
    }

    fn stop(&mut self) -> OrchestrationResult<()> {
        if self.started {
            self.core.pause_running()?;
        }
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> OrchestrationResult<u64> {
        let before = self.core.now_ns();
        self.core
            .sync_boundaries(&mut self.built.platform, before)?;
        let effective_budget = SchedulerCore::cap_budget(&self.built.platform, before, budget_ns);
        if self.core.scheduler.has_free_running() {
            if self.core.scheduler.has_active_execution() {
                let budget = effective_budget.max(1);
                let slice_steps = self.core.scheduler.free_running_steps_for_ns(budget);
                self.core
                    .scheduler
                    .run_quantum_with_slice(budget, slice_steps)
                    .map_err(|error| OrchestrationError::runtime(error.to_string()))?;
            }
        } else {
            self.core
                .scheduler
                .run_default(effective_budget)
                .map_err(|error| OrchestrationError::runtime(error.to_string()))?;
        }
        let now = self.core.now_ns();
        self.core.sync_boundaries(&mut self.built.platform, now)?;
        self.core.after_quantum(&mut self.built)?;
        drain_platform_qos(&self.built.platform, self.core.scheduler.timeline());
        Ok(now.saturating_sub(before))
    }

    fn now_ns(&self) -> u64 {
        self.core.now_ns()
    }

    fn reset_requested(&mut self) -> bool {
        if self.core.reset_requested(&self.built) {
            return true;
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

    fn finish(&mut self) -> OrchestrationResult<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.core.finish(&mut self.built)
    }

    fn take_exit_request(&mut self) -> Option<ExitRequest> {
        if let Some(request) = self.deferred_exit.take() {
            return Some(request);
        }
        self.core
            .take_hook_exit_request()
            .or_else(|| self.built.take_exit_request())
    }

    fn request_guest_poweroff(&mut self) -> OrchestrationResult<bool> {
        if self.deferred_exit.is_some() {
            return Ok(true);
        }
        if let Some(request) = self
            .core
            .take_hook_exit_request()
            .or_else(|| self.built.take_exit_request())
        {
            self.deferred_exit = Some(request);
            return Ok(true);
        }
        self.core.request_guest_poweroff(&mut self.built)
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

    fn hotplug_submit(&mut self, request: SlotRequest) -> OrchestrationResult<SlotSubmit> {
        let controller = self.built.hotplug.as_mut().ok_or_else(|| {
            OrchestrationError::invalid_state("no hotplug slots are declared by this manifest")
        })?;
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
