//! Free-running MTTCG scope state and slice execution.

use super::{FreeRunningLifecycle, FreeRunningScope, FreeRunningState, Scheduler};
use crate::mttcg::run_mttcg_boot;
use rhetsim_core::sync::MutexExt;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(super) fn run_free_running_slice(
    spec: &mut FreeRunningScope,
    limit: u64,
) -> Result<crate::mttcg::MttcgStats, String> {
    let harts = std::mem::take(&mut spec.harts);
    let (restored, result) = run_mttcg_boot(
        harts,
        Arc::clone(&spec.platform),
        crate::mttcg::MttcgBootSpec {
            stop: spec.stop.clone(),
            max_steps: limit,
            interactive: spec.interactive,
            config: &spec.config,
            mode: spec.mode,
            tuning: &spec.tuning,
            console_out: &mut spec.console_out,
            all_output: &mut spec.all_output,
            poll_io: spec.poll_io.as_deref(),
            device_poll: spec.device_poll.as_deref(),
            device_next_event: spec.device_next_event.as_deref(),
            timeline: spec.timeline.clone(),
            fence_epoch: Arc::clone(&spec.fence_epoch),
        },
    );
    spec.harts = restored;
    let stats = result?;
    spec.last_stats = Some(crate::mttcg::MttcgStats {
        steps: stats.steps,
        idle_ticks: stats.idle_ticks,
        paused: stats.paused,
        overrun: stats.overrun,
    });
    Ok(stats)
}

impl Scheduler {
    /// Instruction budget for one free-running slice that keeps the guest
    /// timer axis within `budget_ns` on the smallest declared timebase.
    pub fn free_running_steps_for_ns(&self, budget_ns: u64) -> u64 {
        self.free_running
            .values()
            .map(|state| {
                let hz = u128::from(state.spec.tuning.timebase_hz.max(1));
                let steps = (u128::from(budget_ns) * hz / 1_000_000_000) as u64;
                steps.clamp(1, super::FREE_RUNNING_SLICE_STEPS)
            })
            .min()
            .unwrap_or(super::FREE_RUNNING_SLICE_STEPS)
    }

    /// Attach a free-running MTTCG scope. The scope is registered in the
    /// `Created` state like any other and its units are skipped by the
    /// per-quantum unit loop.
    pub fn attach_free_running(&mut self, scope: u32, spec: FreeRunningScope) {
        self.add_scope(scope);
        self.free_running.insert(scope, FreeRunningState::new(spec));
    }

    /// Attach power lifecycle callbacks to a free-running scope.
    pub fn attach_lifecycle(&mut self, scope: u32, lifecycle: Arc<dyn FreeRunningLifecycle>) {
        self.lifecycles.insert(scope, lifecycle);
    }

    /// Whether `scope` has generic power lifecycle callbacks attached.
    pub fn has_lifecycle(&self, scope: u32) -> bool {
        self.lifecycles.contains_key(&scope)
    }

    /// Whether the scope is driven by the MTTCG engine.
    pub fn is_free_running(&self, scope: u32) -> bool {
        self.free_running.contains_key(&scope)
    }

    /// Whether any scope is driven by the free-running engine.
    pub fn has_free_running(&self) -> bool {
        !self.free_running.is_empty()
    }

    /// Whether any running free-running scope still has work to do.
    pub fn has_active_free_running(&self) -> bool {
        self.free_running.iter().any(|(scope, state)| {
            !state.completed
                && !state.spec.stop.load(Ordering::Acquire)
                && self.scope_is_executing(*scope)
        })
    }

    /// Whether any executable unit in a non-free-running scope is executing.
    pub fn has_active_deterministic_units(&self) -> bool {
        self.units.iter().any(|scoped| {
            !self.free_running.contains_key(&scoped.scope)
                && self.scope_is_executing(scoped.scope)
                && {
                    let mut unit = scoped.unit.lock_or_recover();
                    unit.capability_mut::<rhetsim_kit::unit::ExecutionBackendCapability>()
                        .is_some()
                }
        })
    }

    /// Whether any free-running scope or deterministic executable unit still
    /// has work to run.
    pub fn has_active_execution(&self) -> bool {
        self.has_active_free_running() || self.has_active_deterministic_units()
    }

    /// Whether a free-running scope finished its run.
    pub fn is_free_running_completed(&self, scope: u32) -> bool {
        self.free_running
            .get(&scope)
            .is_some_and(|state| state.completed)
    }

    /// Borrow a free-running scope spec (harts, console sinks, stop flag).
    pub fn free_running_scope(&self, scope: u32) -> Option<&FreeRunningScope> {
        self.free_running.get(&scope).map(|state| &state.spec)
    }

    /// Mutably borrow a free-running scope spec.
    pub fn free_running_scope_mut(&mut self, scope: u32) -> Option<&mut FreeRunningScope> {
        self.free_running
            .get_mut(&scope)
            .map(|state| &mut state.spec)
    }

    /// Clear completion and slice progress of a free-running scope (cold
    /// boot after a power cycle).
    pub fn reset_free_running_progress(&mut self, scope: u32) {
        if let Some(state) = self.free_running.get_mut(&scope) {
            state.retired_steps = 0;
            state.reported_steps = 0;
            state.completed = false;
            state.logged_start = false;
            state.spec.stop.store(false, Ordering::Release);
            state.spec.last_stats = None;
        }
    }

    /// Remove and return a free-running scope spec (harts, console sinks and
    /// stats) so the composition root can recover concrete harts after a run.
    pub fn take_free_running(&mut self, scope: u32) -> Option<FreeRunningScope> {
        self.free_running.remove(&scope).map(|state| state.spec)
    }
}
