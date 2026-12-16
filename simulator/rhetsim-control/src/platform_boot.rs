//! Platform-backed boot sequencer and domain boot operations.
//!
//! `PlatformBootBackend` implements the runtime `BootBackend` contract over
//! the generic `Platform` power/scope state and the `Scheduler` free-running
//! scopes. Entry-layer hooks supply the architecture-specific cold-boot and
//! power-off work through [`PlatformBootOps`], so the sequencing policy stays
//! in the control plane while CPU/asset details stay with the composition
//! root.

use crate::execute::BuiltPlatform;
use rhetsim_component::{
    BoundaryProbe, BoundarySideId, DomainPath, DomainPowerState, ExecutionScopeState, PowerAction,
};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::unit::BootSide;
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
    ) -> Result<(), String>;

    /// Drop domain execution state when a domain is powered off.
    fn power_off_domain(
        &mut self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
    ) -> Result<(), String>;
}

/// Initialize domain scope states from the platform's declared initial power
/// states. When `defer_root` is set, the root scope stays untouched until the
/// boot sequence releases/starts it.
pub fn initialize_scope_power(
    built: &mut BuiltPlatform,
    scheduler: &mut Scheduler,
    defer_root: bool,
) -> Result<(), String> {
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
        match state {
            DomainPowerState::On => {
                if built
                    .platform
                    .scope(scope)
                    .is_some_and(|s| s.state() == ExecutionScopeState::Created)
                {
                    built
                        .platform
                        .start_scope(scope)
                        .map_err(|error| error.to_string())?;
                }
                match scheduler.scope_state(scope) {
                    Some(ScopeRunState::Created) => scheduler
                        .start_scope(scope)
                        .map_err(|error| error.to_string())?,
                    Some(ScopeRunState::Stopped) | Some(ScopeRunState::Paused) => scheduler
                        .restart_scope(scope)
                        .map_err(|error| error.to_string())?,
                    _ => {}
                }
            }
            DomainPowerState::Suspended => {
                if built
                    .platform
                    .scope(scope)
                    .is_some_and(|s| s.state() == ExecutionScopeState::Created)
                {
                    built
                        .platform
                        .start_scope(scope)
                        .map_err(|error| error.to_string())?;
                    built
                        .platform
                        .pause_scope(scope)
                        .map_err(|error| error.to_string())?;
                }
                match scheduler.scope_state(scope) {
                    Some(ScopeRunState::Created) => {
                        scheduler
                            .start_scope(scope)
                            .map_err(|error| error.to_string())?;
                        scheduler
                            .pause_scope(scope)
                            .map_err(|error| error.to_string())?;
                    }
                    Some(ScopeRunState::Running) => scheduler
                        .pause_scope(scope)
                        .map_err(|error| error.to_string())?,
                    _ => {}
                }
            }
            DomainPowerState::Off
            | DomainPowerState::Error
            | DomainPowerState::Resetting
            | DomainPowerState::Transitioning => {
                if built
                    .platform
                    .scope(scope)
                    .is_some_and(|s| s.state() != ExecutionScopeState::Stopped)
                {
                    built
                        .platform
                        .stop_scope(scope)
                        .map_err(|error| error.to_string())?;
                }
                if scheduler.scope_state(scope) != Some(ScopeRunState::Stopped) {
                    scheduler
                        .stop_scope(scope)
                        .map_err(|error| error.to_string())?;
                }
            }
        }
    }
    Ok(())
}

/// Mirror a domain's platform scope state onto its scheduler scope.
pub fn sync_domain_scope(
    built: &mut BuiltPlatform,
    scheduler: &mut Scheduler,
    path: &DomainPath,
) -> OmniResult<()> {
    let Some(scope) = built
        .platform
        .domain(path)
        .and_then(|domain| domain.execution.scope)
    else {
        return Ok(());
    };
    let platform_state = built.platform.scope(scope).map(|scope| scope.state());
    match platform_state {
        Some(ExecutionScopeState::Running) => match scheduler.scope_state(scope) {
            Some(ScopeRunState::Running) => {}
            Some(ScopeRunState::Paused) => scheduler.resume_scope(scope)?,
            _ => scheduler.restart_scope(scope)?,
        },
        Some(ExecutionScopeState::Paused) => match scheduler.scope_state(scope) {
            Some(ScopeRunState::Paused) => {}
            Some(ScopeRunState::Running) => scheduler.pause_scope(scope)?,
            _ => {
                scheduler.restart_scope(scope)?;
                scheduler.pause_scope(scope)?;
            }
        },
        Some(ExecutionScopeState::Stopped) => match scheduler.scope_state(scope) {
            Some(ScopeRunState::Stopped) => {}
            _ => scheduler.stop_scope(scope)?,
        },
        _ => {}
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
    fn path(domain: &str) -> DomainPath {
        DomainPath::new(domain)
    }

    fn active_child_scope(&self, path: &DomainPath) -> Option<u32> {
        self.built
            .platform
            .domain(path)
            .and_then(|domain| domain.execution.scope)
            .filter(|scope| self.scheduler.is_free_running(*scope))
    }

    fn state(&self, path: &DomainPath) -> OmniResult<DomainPowerState> {
        self.built.platform.power_state(path).ok_or_else(|| {
            OmniError::UnitNotFound(format!("boot sequence domain '{}'", path.as_str()))
        })
    }

    fn apply_power(&mut self, path: &DomainPath, action: PowerAction) -> OmniResult<()> {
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

    fn sync_scope(&mut self, path: &DomainPath) -> OmniResult<()> {
        sync_domain_scope(self.built, self.scheduler, path)
    }

    fn probe_ready(
        &self,
        boundary_id: &str,
        side: BootSide,
        register: u8,
        value: u64,
    ) -> OmniResult<bool> {
        let boundary = self.built.platform.boundary(boundary_id).ok_or_else(|| {
            OmniError::UnitNotFound(format!("boot sequence boundary '{boundary_id}'"))
        })?;
        let side = match side {
            BootSide::A => BoundarySideId::A,
            BootSide::B => BoundarySideId::B,
        };
        let probe = BoundaryProbe::DataRegister { index: register };
        Ok(boundary.probe(side, &probe)? == value)
    }
}

impl BootBackend for PlatformBootBackend<'_> {
    fn power_on(&mut self, domain: &str) -> OmniResult<()> {
        let path = Self::path(domain);
        let from = self.state(&path)?;
        let cold = from != DomainPowerState::On;
        self.apply_power(&path, PowerAction::On)?;
        if cold {
            self.ops
                .cold_boot(&path, self.built, self.scheduler)
                .map_err(OmniError::InvalidConfig)?;
        }
        self.sync_scope(&path)?;
        Ok(())
    }

    fn power_off(&mut self, domain: &str) -> OmniResult<()> {
        let path = Self::path(domain);
        self.apply_power(&path, PowerAction::Off)?;
        self.ops
            .power_off_domain(&path, self.built, self.scheduler)
            .map_err(OmniError::InvalidConfig)?;
        self.sync_scope(&path)?;
        Ok(())
    }

    fn reset(&mut self, domain: &str) -> OmniResult<()> {
        let path = Self::path(domain);
        self.built.platform.set_power(&path, PowerAction::Reset)?;
        if let Some(scope) = self
            .built
            .platform
            .domain(&path)
            .and_then(|domain| domain.execution.scope)
        {
            if self.scheduler.scope_state(scope) != Some(ScopeRunState::Stopped) {
                let _ = self.scheduler.stop_scope(scope);
            }
        }
        self.ops
            .cold_boot(&path, self.built, self.scheduler)
            .map_err(OmniError::InvalidConfig)?;
        self.sync_scope(&path)?;
        Ok(())
    }

    fn load_firmware(&mut self, domain: &str) -> OmniResult<()> {
        let path = Self::path(domain);
        if path.is_root() {
            return Ok(());
        }
        if self.built.platform.domain(&path).is_none() {
            return Err(OmniError::UnitNotFound(format!(
                "boot sequence domain '{domain}'"
            )));
        }
        if self.state(&path)? == DomainPowerState::Off {
            return Err(OmniError::InvalidState(format!(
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
    ) -> OmniResult<bool> {
        let path = Self::path(domain);
        let Some(target) = self.active_child_scope(&path) else {
            return Err(OmniError::UnitNotFound(format!(
                "boot sequence wait_ready domain '{domain}' has no active child machine"
            )));
        };
        if self.state(&path)? != DomainPowerState::On {
            return Err(OmniError::InvalidState(format!(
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
        let result = (|| -> OmniResult<bool> {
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

    fn release(&mut self, domain: &str) -> OmniResult<()> {
        self.power_on(domain)?;
        if domain == "root" {
            self.root_released = true;
        }
        Ok(())
    }

    fn delay(&mut self, steps: u64) -> OmniResult<()> {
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
