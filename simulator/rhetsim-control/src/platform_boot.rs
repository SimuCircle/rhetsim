//! Platform-backed boot sequencer and domain boot operations.
//!
//! `PlatformBootBackend` implements the runtime `BootBackend` contract over
//! the generic `Platform` power/scope state and the `Scheduler` free-running
//! scopes. Entry-layer hooks supply the architecture-specific cold-boot and
//! power-off work through [`PlatformBootOps`], so the sequencing policy stays
//! in the control plane while CPU/asset details stay with the composition
//! root.

use crate::execute::BuiltPlatform;
use rhetsim_core::error::{OrchestrationError, OrchestrationResult, RhetError, RhetResult};
use rhetsim_core::unit::BootSide;
use rhetsim_kit::unit::{MachineCoreControlCapability, Unit};
use rhetsim_kit::{
    BoundaryProbe, BoundarySideId, DomainPath, DomainPowerState, ExecutionScopeState, PowerAction,
};
use rhetsim_runtime::scheduler::ScopeRunState;
use rhetsim_runtime::{BootBackend, Scheduler};

/// Ready-poll instruction budget per wait step (matches the historical
/// sequential boot backend).
const READY_BATCH: u64 = 10_000;

/// Architecture/entry hooks used by the platform boot backend.
pub trait PlatformBootOps {
    /// Cold-boot a domain: reset CPU/device state and reload its boot assets.
    /// Root domains have already been prepared by realization and may no-op.
    fn cold_boot(
        &mut self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
    ) -> OrchestrationResult<()>;

    /// Drop domain execution state when a domain is powered off.
    fn power_off_domain(
        &mut self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
    ) -> OrchestrationResult<()>;
}

/// Initialize domain scope states from the platform's declared initial power
/// states. When `defer_root` is set, the root scope stays untouched until the
/// boot sequence releases/starts it.
pub fn initialize_scope_power(
    built: &mut BuiltPlatform,
    scheduler: &mut Scheduler,
    defer_root: bool,
) -> OrchestrationResult<()> {
    let domains: Vec<(DomainPath, Option<u32>, DomainPowerState)> = built
        .platform
        .domains
        .iter()
        .map(|domain| {
            let state = built
                .platform
                .power_state(&domain.path)
                .unwrap_or(DomainPowerState::On);
            (domain.path.clone(), domain.execution.scope, state)
        })
        .collect();
    for (path, scope, state) in domains {
        let Some(scope) = scope else {
            continue;
        };
        if path.is_root() && defer_root {
            continue;
        }
        // Share the platform's authoritative scope handle with the scheduler
        // before transitioning it.
        if let Some(handle) = built.platform.scope(scope).cloned() {
            scheduler.add_execution_scope(handle);
        }
        match state {
            DomainPowerState::On => match scheduler.scope_state(scope) {
                Some(ExecutionScopeState::Created) => scheduler
                    .start_scope(scope)
                    .map_err(|error| OrchestrationError::runtime(error.to_string()))?,
                Some(ExecutionScopeState::Stopped) => scheduler
                    .restart_scope(scope)
                    .map_err(|error| OrchestrationError::runtime(error.to_string()))?,
                Some(ExecutionScopeState::Paused) => scheduler
                    .resume_scope(scope)
                    .map_err(|error| OrchestrationError::runtime(error.to_string()))?,
                _ => {}
            },
            DomainPowerState::Suspended => match scheduler.scope_state(scope) {
                Some(ExecutionScopeState::Created) => {
                    scheduler
                        .start_scope(scope)
                        .map_err(|error| OrchestrationError::runtime(error.to_string()))?;
                    scheduler
                        .pause_scope(scope)
                        .map_err(|error| OrchestrationError::runtime(error.to_string()))?;
                }
                Some(ExecutionScopeState::Running) => scheduler
                    .pause_scope(scope)
                    .map_err(|error| OrchestrationError::runtime(error.to_string()))?,
                _ => {}
            },
            DomainPowerState::Off
            | DomainPowerState::Error
            | DomainPowerState::Resetting
            | DomainPowerState::Transitioning => {
                if scheduler.scope_state(scope) != Some(ExecutionScopeState::Stopped) {
                    scheduler
                        .stop_scope(scope)
                        .map_err(|error| OrchestrationError::runtime(error.to_string()))?;
                }
            }
        }
    }
    Ok(())
}

/// Scope state is owned by the shared [`ExecutionScope`]; platform power
/// actions and scheduler transitions mutate the same authoritative handle.
/// For standalone schedulers that were not handed the platform handle, adopt
/// it here so both sides converge on the same authoritative state.
pub fn sync_domain_scope(
    built: &mut BuiltPlatform,
    scheduler: &mut Scheduler,
    path: &DomainPath,
) -> RhetResult<()> {
    let Some(scope) = built
        .platform
        .domain(path)
        .and_then(|domain| domain.execution.scope)
    else {
        return Ok(());
    };
    let Some(handle) = built.platform.scope(scope).cloned() else {
        return Ok(());
    };
    if scheduler.scope_state(scope) != Some(handle.state()) {
        scheduler.add_execution_scope(handle);
    }
    Ok(())
}

/// Boot-sequencer backend over the realized platform and scheduler.
pub struct PlatformBootBackend<'a> {
    /// Built platform being booted.
    pub built: &'a mut BuiltPlatform,
    /// Scheduler owning the free-running scopes.
    pub scheduler: &'a mut Scheduler,
    /// Entry-supplied cold boot / power-off operations.
    pub ops: &'a mut dyn PlatformBootOps,
    /// Set by `Release { domain: "root" }`.
    pub root_released: bool,
}

impl PlatformBootBackend<'_> {
    fn path(&self, domain: &str) -> DomainPath {
        self.built
            .platform
            .resolve_domain_path(domain)
            .unwrap_or_else(|| DomainPath::new(domain))
    }

    fn active_child_scope(&self, path: &DomainPath) -> Option<u32> {
        self.built
            .platform
            .domain(path)
            .and_then(|domain| domain.execution.scope)
            .filter(|scope| self.scheduler.is_free_running(*scope))
    }

    fn state(&self, path: &DomainPath) -> RhetResult<DomainPowerState> {
        self.built.platform.power_state(path).ok_or_else(|| {
            RhetError::UnitNotFound(format!("boot sequence domain '{}'", path.as_str()))
        })
    }

    fn apply_power(&mut self, path: &DomainPath, action: PowerAction) -> RhetResult<()> {
        let from = self.state(path)?;
        let to = match action {
            PowerAction::Off => DomainPowerState::Off,
            PowerAction::Suspend => DomainPowerState::Suspended,
            PowerAction::On | PowerAction::Reset | PowerAction::Resume => DomainPowerState::On,
        };
        if action == PowerAction::Reset || from != to {
            self.built.platform.set_power(path, action)?;
        }
        Ok(())
    }

    fn scope_states(&self, path: &DomainPath) -> Vec<(u32, ExecutionScopeState)> {
        self.built
            .platform
            .scopes_for_domain(path)
            .into_iter()
            .filter_map(|scope| {
                self.built
                    .platform
                    .scope(scope)
                    .map(|handle| (scope, handle.state()))
            })
            .collect()
    }

    fn sync_scope_effects(&mut self, previous: Vec<(u32, ExecutionScopeState)>) -> RhetResult<()> {
        for (scope, previous_state) in previous {
            self.scheduler
                .sync_scope_power_transition(scope, previous_state)?;
        }
        Ok(())
    }

    fn probe_ready(
        &self,
        boundary_id: &str,
        side: BootSide,
        register: u8,
        value: u64,
    ) -> RhetResult<bool> {
        let boundary = self.built.platform.boundary(boundary_id).ok_or_else(|| {
            RhetError::UnitNotFound(format!("boot sequence boundary '{boundary_id}'"))
        })?;
        let side = match side {
            BootSide::A => BoundarySideId::A,
            BootSide::B => BoundarySideId::B,
        };
        let probe = BoundaryProbe::DataRegister { index: register };
        let observed = match boundary.probe_ops() {
            Some(ops) => ops.probe(side, &probe)?,
            None => return Err(RhetError::NotSupported("boundary probe")),
        };
        Ok(observed == value)
    }
}

impl BootBackend for PlatformBootBackend<'_> {
    fn power_on(&mut self, domain: &str) -> RhetResult<()> {
        let path = self.path(domain);
        let from = self.state(&path)?;
        let cold = from != DomainPowerState::On;
        let previous = self.scope_states(&path);
        self.apply_power(&path, PowerAction::On)?;
        if cold {
            self.ops
                .cold_boot(&path, self.built, self.scheduler)
                .map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
        }
        self.sync_scope_effects(previous)?;
        Ok(())
    }

    fn power_off(&mut self, domain: &str) -> RhetResult<()> {
        let path = self.path(domain);
        let previous = self.scope_states(&path);
        self.apply_power(&path, PowerAction::Off)?;
        self.ops
            .power_off_domain(&path, self.built, self.scheduler)
            .map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
        self.sync_scope_effects(previous)?;
        Ok(())
    }

    fn reset(&mut self, domain: &str) -> RhetResult<()> {
        let path = self.path(domain);
        let scopes = self.built.platform.scopes_for_domain(&path);
        self.built.platform.set_power(&path, PowerAction::Reset)?;
        self.ops
            .cold_boot(&path, self.built, self.scheduler)
            .map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
        for scope in scopes {
            self.scheduler.cold_boot_scope(scope)?;
        }
        Ok(())
    }

    fn load_firmware(&mut self, domain: &str) -> RhetResult<()> {
        let path = self.path(domain);
        if path.is_root() {
            return Ok(());
        }
        if self.built.platform.domain(&path).is_none() {
            return Err(RhetError::UnitNotFound(format!(
                "boot sequence domain '{domain}'"
            )));
        }
        if self.state(&path)? == DomainPowerState::Off {
            return Err(RhetError::InvalidState(format!(
                "boot sequence: domain '{domain}' has no machine; add a power_on step first"
            )));
        }
        Ok(())
    }

    fn run_until_ready(
        &mut self,
        domain: &str,
        boundary: &str,
        side: BootSide,
        register: u8,
        value: u64,
        timeout_steps: u64,
    ) -> RhetResult<bool> {
        let path = self.path(domain);
        let Some(target) = self.active_child_scope(&path) else {
            return Err(RhetError::UnitNotFound(format!(
                "boot sequence wait_ready domain '{domain}' has no active child machine"
            )));
        };
        if self.state(&path)? != DomainPowerState::On {
            return Err(RhetError::InvalidState(format!(
                "boot sequence: domain '{domain}' is not powered on"
            )));
        }
        // Isolate the target: pause every other running scope for the wait.
        let all_scopes: Vec<u32> = self.built.scopes.iter().map(|scope| scope.id).collect();
        let mut paused = Vec::new();
        for scope in all_scopes {
            if scope != target && self.scheduler.scope_state(scope) == Some(ScopeRunState::Running)
            {
                let _ = self.scheduler.pause_scope(scope);
                paused.push(scope);
            }
        }
        let result = (|| -> RhetResult<bool> {
            let mut retired = 0u64;
            loop {
                if self.probe_ready(boundary, side, register, value)? {
                    return Ok(true);
                }
                if retired >= timeout_steps {
                    return Ok(false);
                }
                let chunk = (timeout_steps - retired).clamp(1, READY_BATCH);
                let before = self
                    .scheduler
                    .free_running_scope(target)
                    .and_then(|spec| spec.last_stats.as_ref().map(|stats| stats.steps))
                    .unwrap_or(0);
                self.scheduler.run_quantum_with_slice(1, chunk)?;
                let after = self
                    .scheduler
                    .free_running_scope(target)
                    .and_then(|spec| spec.last_stats.as_ref().map(|stats| stats.steps))
                    .unwrap_or(before);
                retired = retired.saturating_add(after.saturating_sub(before).max(1));
            }
        })();
        for scope in paused {
            let _ = self.scheduler.resume_scope(scope);
        }
        result
    }

    fn release(&mut self, domain: &str) -> RhetResult<()> {
        self.power_on(domain)?;
        if domain == "root" {
            self.root_released = true;
        }
        Ok(())
    }

    fn delay(&mut self, steps: u64) -> RhetResult<()> {
        let root_scope = self.built.platform.root().execution.scope;
        let scope_ids: Vec<u32> = self.built.scopes.iter().map(|scope| scope.id).collect();
        for scope in scope_ids {
            if Some(scope) == root_scope {
                continue;
            }
            if let Some(spec) = self.scheduler.free_running_scope_mut(scope) {
                spec.platform.tick(steps);
                for hart in &mut spec.harts {
                    hart.sync_interrupts();
                    let _ = hart.wake_from_wfi();
                }
            }
        }
        Ok(())
    }
}

/// Apply explicit JIT enable/threshold controls to executable units.
pub fn apply_jit_controls(
    units: &mut [Box<dyn Unit>],
    jit_disabled: bool,
    hot_threshold: Option<u32>,
) {
    for unit in units {
        let Some(c) = unit.capability_mut::<MachineCoreControlCapability>() else {
            continue;
        };
        if jit_disabled {
            c.set_jit_enabled(false);
        }
        if let Some(t) = hot_threshold {
            c.set_jit_hot_threshold(t);
        }
    }
}
