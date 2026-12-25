//! Shared scheduler construction, scope lifecycle and boundary-sync helpers.
//!
//! Both the blocking batch loop (`execute/run.rs`) and the incremental
//! `SchedulerRuntime` (`execute/runtime.rs`) wrap this core so scheduler
//! attachment, scope state transitions, boundary sync and hook invocation do
//! not drift apart.

use super::{BuiltPlatform, PlatformHooks, RunOptions, RuntimeContext, ScopeId};
use rhetsim_core::error::{OrchestrationError, OrchestrationResult};
use rhetsim_core::host::ExitRequest;
use rhetsim_core::time::TimelineHandle;
use rhetsim_kit::ExecutionScopeState;
use rhetsim_realizer::Platform;
use rhetsim_runtime::{Scheduler, SimClock};
use std::sync::Arc;

/// Shared scheduler core with hooks and scope ids.
pub(super) struct SchedulerCore {
    pub(super) scheduler: Scheduler,
    pub(super) hooks: Option<Box<dyn PlatformHooks>>,
    pub(super) scope_ids: Vec<ScopeId>,
}

/// Register the platform's authoritative execution scope handles on a
/// scheduler. Scope lifecycle state then has one owner: the ExecutionScope.
pub(super) fn attach_platform_scopes(scheduler: &mut Scheduler, platform: &Platform) {
    let scopes: Vec<_> = platform.scopes().to_vec();
    for scope in scopes {
        scheduler.add_execution_scope(scope);
    }
}

/// Drain timed QoS completions from platform boundaries into the timeline.
pub(super) fn drain_platform_qos(platform: &Platform, timeline: Option<&TimelineHandle>) {
    let adapters: Vec<Arc<rhetsim_core::qos::TimedQosAdapter>> = platform
        .boundaries()
        .iter()
        .filter_map(|boundary| boundary.qos_ops().and_then(|ops| ops.timed_qos()))
        .collect();
    crate::qos_timing::drain_qos_completions(&adapters, timeline);
}

impl SchedulerCore {
    /// Build the scheduler and attach every scope/free-running/lifecycle
    /// component declared by `built`.
    pub(super) fn new(built: &mut BuiltPlatform, options: &RunOptions, sim_now: u64) -> Self {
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
            scheduler,
            hooks,
            scope_ids,
        }
    }

    /// Start scopes through hooks when installed, otherwise start/resume every
    /// scope directly.
    pub(super) fn start(&mut self, built: &mut BuiltPlatform) -> OrchestrationResult<()> {
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built,
                scheduler: &mut self.scheduler,
            };
            hooks.start(&mut ctx)
        } else {
            self.start_or_resume_scopes()
        }
    }

    /// Resume paused or created scopes without invoking hooks.
    pub(super) fn resume_scopes(&mut self) -> OrchestrationResult<()> {
        for id in self.scope_ids.clone() {
            match self.scheduler.scope_state(id) {
                Some(ExecutionScopeState::Paused) => {
                    self.scheduler.resume_scope(id).map_err(|error| {
                        OrchestrationError::runtime(format!("resume scope {id}: {error}"))
                    })?
                }
                Some(ExecutionScopeState::Created) => {
                    self.scheduler.start_scope(id).map_err(|error| {
                        OrchestrationError::runtime(format!("start scope {id}: {error}"))
                    })?
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn start_or_resume_scopes(&mut self) -> OrchestrationResult<()> {
        for id in self.scope_ids.clone() {
            match self.scheduler.scope_state(id) {
                Some(ExecutionScopeState::Created) => {
                    self.scheduler.start_scope(id).map_err(|error| {
                        OrchestrationError::runtime(format!("start scope {id}: {error}"))
                    })?
                }
                Some(ExecutionScopeState::Paused) => {
                    self.scheduler.resume_scope(id).map_err(|error| {
                        OrchestrationError::runtime(format!("resume scope {id}: {error}"))
                    })?
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Pause every running scope.
    pub(super) fn pause_running(&mut self) -> OrchestrationResult<()> {
        for id in self.scope_ids.clone() {
            if self.scheduler.scope_state(id) == Some(ExecutionScopeState::Running) {
                self.scheduler.pause_scope(id).map_err(|error| {
                    OrchestrationError::runtime(format!("pause scope {id}: {error}"))
                })?;
            }
        }
        Ok(())
    }

    /// Stop every scope while preserving its state (batch end).
    pub(super) fn stop_preserving_state(&mut self) {
        for id in &self.scope_ids {
            let _ = self.scheduler.stop_scope_preserving_state(*id);
        }
    }

    /// Synchronize platform boundaries at `now_ns`.
    pub(super) fn sync_boundaries(
        &self,
        platform: &mut Platform,
        now_ns: u64,
    ) -> OrchestrationResult<()> {
        platform
            .sync_boundaries(now_ns)
            .map_err(|error| OrchestrationError::runtime(error.to_string()))
    }

    /// Clamp a quantum budget to the next boundary event, when one is armed.
    pub(super) fn cap_budget(platform: &Platform, now_ns: u64, budget: u64) -> u64 {
        if let Some(next) = platform.next_boundary_event_ns() {
            let cap = next.saturating_sub(now_ns);
            if cap > 0 && cap < budget {
                return cap;
            }
        }
        budget
    }

    /// Run `hooks.after_quantum` when hooks are installed.
    pub(super) fn after_quantum(&mut self, built: &mut BuiltPlatform) -> OrchestrationResult<()> {
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built,
                scheduler: &mut self.scheduler,
            };
            hooks.after_quantum(&mut ctx)?;
        }
        Ok(())
    }

    /// Run `hooks.finish` when hooks are installed.
    pub(super) fn finish(&mut self, built: &mut BuiltPlatform) -> OrchestrationResult<()> {
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built,
                scheduler: &mut self.scheduler,
            };
            hooks.finish(&mut ctx)?;
        }
        Ok(())
    }

    /// Ask hooks whether a guest reset was requested.
    pub(super) fn reset_requested(&mut self, built: &BuiltPlatform) -> bool {
        self.hooks
            .as_mut()
            .is_some_and(|hooks| hooks.reset_requested(built))
    }

    /// Take an exit request captured by hooks, if any.
    pub(super) fn take_hook_exit_request(&mut self) -> Option<ExitRequest> {
        self.hooks
            .as_mut()
            .and_then(|hooks| hooks.take_exit_request())
    }

    /// Request graceful guest poweroff through hooks, when installed.
    pub(super) fn request_guest_poweroff(
        &mut self,
        built: &mut BuiltPlatform,
    ) -> OrchestrationResult<bool> {
        if let Some(hooks) = self.hooks.as_mut() {
            let mut ctx = RuntimeContext {
                built,
                scheduler: &mut self.scheduler,
            };
            return hooks.request_guest_poweroff(&mut ctx);
        }
        Ok(false)
    }

    pub(super) fn now_ns(&self) -> u64 {
        self.scheduler.now_ns()
    }
}
