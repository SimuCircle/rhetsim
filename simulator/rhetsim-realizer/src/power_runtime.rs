//! Reusable power application helpers (F1.10).
//!
//! The generic `Platform` and the Linux boot coordinator share the same
//! scope/boundary transition semantics; only the domain runtime differs.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_kit::{
    Boundary, BoundaryState, DomainPath, ExecutionScope, ExecutionScopeState, PowerAction, ScopeId,
};

/// Apply one power action to an execution scope.
pub fn apply_scope_power(
    scopes: &mut [ExecutionScope],
    id: ScopeId,
    action: PowerAction,
) -> RhetResult<()> {
    let scope = scopes
        .iter_mut()
        .find(|scope| scope.id() == id)
        .ok_or_else(|| RhetError::UnitNotFound(format!("scope {id}")))?;
    let state = scope.state();
    match action {
        PowerAction::Off => {
            if state != ExecutionScopeState::Stopped {
                scope.stop()?;
            }
        }
        PowerAction::On => match state {
            ExecutionScopeState::Stopped => scope.restart()?,
            ExecutionScopeState::Created => scope.start()?,
            ExecutionScopeState::Paused => scope.resume()?,
            ExecutionScopeState::Running => {}
        },
        PowerAction::Suspend => {
            if state == ExecutionScopeState::Running {
                scope.pause()?;
            }
        }
        PowerAction::Resume => {
            if state == ExecutionScopeState::Paused {
                scope.resume()?;
            }
        }
        PowerAction::Reset => {
            if state != ExecutionScopeState::Stopped {
                scope.stop()?;
            }
            scope.restart()?;
        }
    }
    Ok(())
}

/// Quiesce, reset and re-arm every boundary that has a side in `target`.
pub fn reset_boundaries_touching(
    boundaries: &mut [Box<dyn Boundary>],
    target: &DomainPath,
) -> RhetResult<()> {
    for boundary in boundaries {
        if !boundary.sides().iter().any(|side| &side.domain == target) {
            continue;
        }
        if boundary.state() == BoundaryState::Armed {
            boundary.quiesce()?;
        }
        boundary.reset()?;
        boundary.arm()?;
    }
    Ok(())
}
