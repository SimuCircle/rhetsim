//! Scope, unit, and sync-bus registration and lifecycle transitions.

use super::{Scheduler, SchedulerState, ScopeRunState, ScopedSyncBus, ScopedUnit, UnitArc};
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_kit::{DomainPath, ExecutionScope, ExecutionScopeKind, ScopeOrigin};
use std::sync::Arc;

impl Scheduler {
    /// Register a standalone scope in the `Created` state.
    pub fn add_scope(&mut self, scope: u32) {
        if self.scope_handle(scope).is_none() {
            self.scopes.push(ExecutionScope::new(
                scope,
                ExecutionScopeKind::Deterministic,
                ScopeOrigin::Domain(DomainPath::root()),
            ));
        }
    }

    /// Register an authoritative execution scope handle (shared with Platform).
    pub fn add_execution_scope(&mut self, scope: ExecutionScope) {
        if let Some(slot) = self.scope_handle_mut(scope.id()) {
            *slot = scope;
        } else {
            self.scopes.push(scope);
        }
    }

    /// Register a unit in a scope. A missing standalone scope is auto-created
    /// Running; an attached platform scope keeps its existing state.
    pub fn add_unit_in_scope(&mut self, scope: u32, unit: UnitArc) {
        if self.scope_handle(scope).is_none() {
            self.add_scope(scope);
            if let Some(handle) = self.scope_handle_mut(scope) {
                let _ = handle.start();
            }
        }
        self.units.push(ScopedUnit { scope, unit });
    }

    /// Attach a SyncBus to a scope. Only units in that scope are bound.
    pub fn attach_sync_bus_in_scope(&mut self, scope: u32, mut bus: SyncBus) {
        if self.scope_handle(scope).is_none() {
            self.add_scope(scope);
            if let Some(handle) = self.scope_handle_mut(scope) {
                let _ = handle.start();
            }
        }
        let units: Vec<UnitArc> = self
            .units
            .iter()
            .filter(|scoped| scoped.scope == scope)
            .map(|scoped| Arc::clone(&scoped.unit))
            .collect();
        bus.bind_units(&units);
        bus.set_timeline(self.timeline.clone());
        self.sync_buses.push(ScopedSyncBus { scope, bus });
    }

    /// Attach a deterministic timeline. It is shared with all SyncBuses.
    pub fn attach_timeline(&mut self, timeline: TimelineHandle) {
        self.timeline = Some(timeline.clone());
        for scoped in &mut self.sync_buses {
            scoped.bus.set_timeline(Some(timeline.clone()));
        }
        for bus in self.auto_sync_buses.values_mut() {
            bus.set_timeline(Some(timeline.clone()));
        }
    }

    /// The attached timeline, if any.
    pub fn timeline(&self) -> Option<&TimelineHandle> {
        self.timeline.as_ref()
    }

    /// Current simulation time in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }

    /// Set the starting simulation time.
    pub fn set_now_ns(&mut self, now_ns: u64) {
        self.clock.set_now_ns(now_ns);
    }

    /// First explicit SyncBus, else the first automatic bus.
    pub fn sync_bus(&self) -> Option<&SyncBus> {
        self.sync_buses
            .first()
            .map(|scoped| &scoped.bus)
            .or_else(|| self.auto_sync_buses.values().next())
    }

    /// All explicit SyncBuses.
    pub fn sync_buses(&self) -> impl Iterator<Item = &SyncBus> {
        self.sync_buses.iter().map(|scoped| &scoped.bus)
    }

    /// First explicit SyncBus attached to a scope, else its automatic bus.
    pub fn sync_bus_for_scope(&self, scope: u32) -> Option<&SyncBus> {
        self.sync_buses
            .iter()
            .find(|scoped| scoped.scope == scope)
            .map(|scoped| &scoped.bus)
            .or_else(|| self.auto_sync_buses.get(&scope))
    }

    pub fn state(&self) -> SchedulerState {
        self.state
    }

    fn scope_handle(&self, scope: u32) -> Option<&ExecutionScope> {
        self.scopes.iter().find(|handle| handle.id() == scope)
    }

    fn scope_handle_mut(&mut self, scope: u32) -> Option<&mut ExecutionScope> {
        self.scopes.iter_mut().find(|handle| handle.id() == scope)
    }

    fn scope_mut(&mut self, scope: u32) -> OmniResult<&mut ExecutionScope> {
        self.scope_handle_mut(scope)
            .ok_or_else(|| OmniError::UnitNotFound(format!("scope {scope}")))
    }

    /// Scope lifecycle state, if registered.
    pub fn scope_state(&self, scope: u32) -> Option<ScopeRunState> {
        self.scope_handle(scope).map(ExecutionScope::state)
    }

    fn notify_scope_pause(&self, scope: u32) -> OmniResult<()> {
        for scoped in &self.units {
            if scoped.scope != scope {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(backend) =
                unit.capability_mut::<rhetsim_kit::unit::ExecutionBackendCapability>()
            {
                if backend.supports_pause() {
                    backend.pause()?;
                }
            }
        }
        Ok(())
    }

    fn notify_scope_resume(&self, scope: u32) -> OmniResult<()> {
        for scoped in &self.units {
            if scoped.scope != scope {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(backend) =
                unit.capability_mut::<rhetsim_kit::unit::ExecutionBackendCapability>()
            {
                if backend.supports_pause() {
                    backend.resume()?;
                }
            }
        }
        Ok(())
    }

    /// Created -> Running.
    pub fn start_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.start()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Running.name()),
        );
        Ok(())
    }

    /// Running -> Paused.
    pub fn pause_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.pause()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Paused.name()),
        );
        self.notify_scope_pause(scope)?;
        Ok(())
    }

    /// Paused -> Running.
    pub fn resume_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.resume()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Running.name()),
        );
        self.notify_scope_resume(scope)?;
        Ok(())
    }

    /// Restart a Created/Stopped/Paused scope into Running (power-on after a
    /// power cycle or reset). Free-running progress is cleared; a scope that
    /// was Stopped cold-boots its harts/assets before running again.
    pub fn restart_scope(&mut self, scope: u32) -> OmniResult<()> {
        let previous = self
            .scope_state(scope)
            .ok_or_else(|| OmniError::UnitNotFound(format!("scope {scope}")))?;
        match previous {
            ScopeRunState::Created => self.scope_mut(scope)?.start()?,
            ScopeRunState::Stopped => self.scope_mut(scope)?.restart()?,
            ScopeRunState::Paused => self.scope_mut(scope)?.resume()?,
            ScopeRunState::Running => {
                return Err(OmniError::InvalidState(format!(
                    "scope {scope}: {} -> {}",
                    previous.name(),
                    ScopeRunState::Running.name()
                )));
            }
        }
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Running.name()),
        );
        self.reset_free_running_progress(scope);
        if previous == ScopeRunState::Stopped {
            if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                if let Some(state) = self.free_running.get_mut(&scope) {
                    lifecycle
                        .cold_boot(&mut state.spec.harts)
                        .map_err(OmniError::InvalidState)?;
                }
            }
        }
        self.notify_scope_resume(scope)?;
        Ok(())
    }

    /// Stop a scope without firing power-off lifecycle hooks (used for run
    /// teardown, where the realized platform is still inspected afterwards).
    pub fn stop_scope_preserving_state(&mut self, scope: u32) -> OmniResult<()> {
        self.scope_mut(scope)?.stop()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Stopped.name()),
        );
        Ok(())
    }

    /// Any non-stopped state -> Stopped. A running free-running scope
    /// discards its state on power-off.
    pub fn stop_scope(&mut self, scope: u32) -> OmniResult<()> {
        let previous = self
            .scope_state(scope)
            .ok_or_else(|| OmniError::UnitNotFound(format!("scope {scope}")))?;
        self.scope_mut(scope)?.stop()?;
        self.record(
            "scheduler.scope",
            format!("scope={scope} state={}", ScopeRunState::Stopped.name()),
        );
        if previous != ScopeRunState::Stopped {
            if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                if let Some(state) = self.free_running.get_mut(&scope) {
                    lifecycle
                        .power_off(&mut state.spec.harts)
                        .map_err(OmniError::InvalidState)?;
                }
            }
        }
        Ok(())
    }

    /// Run free-running lifecycle side effects after a platform power action
    /// already changed the shared scope state from `previous` to its current
    /// state. Ordinary pause/resume transitions need no extra work.
    pub fn sync_scope_power_transition(
        &mut self,
        scope: u32,
        previous: ScopeRunState,
    ) -> OmniResult<()> {
        let Some(current) = self.scope_state(scope) else {
            return Ok(());
        };
        if previous == current {
            return Ok(());
        }
        if current == ScopeRunState::Stopped {
            if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                if let Some(state) = self.free_running.get_mut(&scope) {
                    lifecycle
                        .power_off(&mut state.spec.harts)
                        .map_err(OmniError::InvalidState)?;
                }
            }
            return Ok(());
        }
        match (previous, current) {
            (ScopeRunState::Stopped, ScopeRunState::Running)
            | (ScopeRunState::Created, ScopeRunState::Running) => {
                self.reset_free_running_progress(scope);
                if previous == ScopeRunState::Stopped {
                    if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
                        if let Some(state) = self.free_running.get_mut(&scope) {
                            lifecycle
                                .cold_boot(&mut state.spec.harts)
                                .map_err(OmniError::InvalidState)?;
                        }
                    }
                }
                self.notify_scope_resume(scope)?;
            }
            (ScopeRunState::Paused, ScopeRunState::Running) => {
                self.notify_scope_resume(scope)?;
            }
            (ScopeRunState::Running, ScopeRunState::Paused) => {
                self.notify_scope_pause(scope)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Cold-boot a free-running scope after an in-place reset: clear slice
    /// progress and discard/reload its backend state through the lifecycle.
    pub fn cold_boot_scope(&mut self, scope: u32) -> OmniResult<()> {
        self.reset_free_running_progress(scope);
        if let Some(lifecycle) = self.lifecycles.get(&scope).cloned() {
            if let Some(state) = self.free_running.get_mut(&scope) {
                lifecycle
                    .cold_boot(&mut state.spec.harts)
                    .map_err(OmniError::InvalidState)?;
            }
        }
        Ok(())
    }
}

impl Scheduler {
    pub fn units_count(&self) -> usize {
        self.units.len()
    }

    pub(super) fn any_scope_running(&self) -> bool {
        self.scopes
            .iter()
            .any(|handle| handle.state().is_executing())
    }

    pub(super) fn scope_is_executing(&self, scope: u32) -> bool {
        self.scope_handle(scope)
            .is_some_and(|handle| handle.state().is_executing())
    }

    pub(super) fn scope_is_clocked(&self, scope: u32) -> bool {
        self.scope_handle(scope)
            .is_some_and(|handle| handle.state().is_clocked())
    }
}
