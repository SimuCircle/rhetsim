//! Boot-side guest PowerControl service (F1.10).
//!
//! Drains Channel power requests at a deterministic scheduler step boundary,
//! authorizes them through the platform PowerManager and applies the
//! resulting transition to the platform scopes, scheduler scopes and the
//! entry-supplied cold-boot hooks.

use rhetsim_control::{BuiltPlatform, OrchestrationError, PlatformBootOps};
use rhetsim_core::error::RhetError;
use rhetsim_kit::{
    BoundaryPowerCompletion, BoundaryPowerRequest, BoundaryPowerResult, BoundarySideId, DomainPath,
    ExecutionScopeState, PowerAction,
};
use rhetsim_runtime::Scheduler;
use tracing::{info, warn};

fn map_power_error(error: &RhetError) -> BoundaryPowerResult {
    match error {
        RhetError::PermissionDenied(_) => BoundaryPowerResult::Denied,
        RhetError::Busy(_) => BoundaryPowerResult::Busy,
        RhetError::InvalidState(_) => BoundaryPowerResult::InvalidState,
        RhetError::NotSupported(_) => BoundaryPowerResult::NotSupported,
        RhetError::UnitNotFound(_) => BoundaryPowerResult::BadTarget,
        _ => BoundaryPowerResult::Error,
    }
}

fn complete(built: &mut BuiltPlatform, boundary_id: &str, completion: BoundaryPowerCompletion) {
    let Some(boundary) = built
        .platform
        .boundaries
        .iter_mut()
        .find(|boundary| boundary.id().as_str() == boundary_id)
    else {
        warn!(
            target: "boot",
            "power completion for unknown boundary '{boundary_id}'"
        );
        return;
    };
    if let Err(error) = boundary.complete_power_request(completion) {
        warn!(target: "boot", "cannot complete power request: {error}");
    }
}

fn process_request(
    request: BoundaryPowerRequest,
    built: &mut BuiltPlatform,
    scheduler: &mut Scheduler,
    ops: &mut dyn PlatformBootOps,
    active_children: &[DomainPath],
) {
    let Some(target) = built
        .platform
        .boundaries()
        .iter()
        .find(|boundary| boundary.id() == &request.boundary)
        .map(|boundary| boundary.sides()[request.side.peer().index()].domain.clone())
    else {
        warn!(
            target: "boot",
            "power request for unknown boundary '{}'",
            request.boundary
        );
        return;
    };
    info!(
        target: "boot",
        "power request boundary={} side={} target={} action={} seq={}",
        request.boundary,
        request.side.name(),
        target.as_str(),
        request.action.name(),
        request.sequence
    );
    let action_code = request.action.code();
    if !active_children.iter().any(|child| child == &target) {
        complete(
            built,
            request.boundary.as_str(),
            BoundaryPowerCompletion {
                side: request.side,
                action_code,
                sequence: request.sequence,
                result: BoundaryPowerResult::NotSupported,
            },
        );
        return;
    }
    let scopes = built.platform.scopes_for_domain(&target);
    let previous: Vec<(u32, ExecutionScopeState)> = scopes
        .iter()
        .filter_map(|scope| {
            built
                .platform
                .scope(*scope)
                .map(|handle| (*scope, handle.state()))
        })
        .collect();
    let result = match built.platform.request_power(
        request.boundary.as_str(),
        request.side,
        &target,
        request.action,
    ) {
        Ok(()) => {
            let applied = match request.action {
                PowerAction::Off => ops.power_off_domain(&target, built, scheduler),
                PowerAction::On => ops.cold_boot(&target, built, scheduler),
                PowerAction::Reset => {
                    let mut reset = ops.cold_boot(&target, built, scheduler);
                    if reset.is_ok() {
                        for scope in &scopes {
                            if let Err(error) = scheduler.cold_boot_scope(*scope) {
                                reset = Err(OrchestrationError::runtime(format!(
                                    "power reset cold-boot failed for scope {scope}: {error}"
                                )));
                                break;
                            }
                        }
                    }
                    reset
                }
                PowerAction::Suspend | PowerAction::Resume => Ok(()),
            };
            match applied {
                Ok(()) => {
                    let mut synced = Ok(());
                    if request.action != PowerAction::Reset {
                        for (scope, previous_state) in previous {
                            if let Err(error) =
                                scheduler.sync_scope_power_transition(scope, previous_state)
                            {
                                synced = Err(error);
                                break;
                            }
                        }
                    }
                    match synced {
                        Ok(()) => BoundaryPowerResult::Ok,
                        Err(error) => {
                            warn!(
                                target: "boot",
                                "power scope sync failed: target={} action={}: {error}",
                                target.as_str(),
                                request.action.name()
                            );
                            BoundaryPowerResult::Error
                        }
                    }
                }
                Err(error) => {
                    warn!(
                        target: "boot",
                        "power action failed: target={} action={}: {error}",
                        target.as_str(),
                        request.action.name()
                    );
                    BoundaryPowerResult::Error
                }
            }
        }
        Err(error) => {
            let result = map_power_error(&error);
            warn!(
                target: "boot",
                "power request denied: boundary={} side={} target={} action={}: {error}",
                request.boundary,
                request.side.name(),
                target.as_str(),
                request.action.name()
            );
            result
        }
    };
    complete(
        built,
        request.boundary.as_str(),
        BoundaryPowerCompletion {
            side: request.side,
            action_code,
            sequence: request.sequence,
            result,
        },
    );
    info!(
        target: "boot",
        "power complete boundary={} side={} target={} action={} seq={} result={} state={}",
        request.boundary,
        request.side.name(),
        target.as_str(),
        request.action.name(),
        request.sequence,
        result.name(),
        built
            .platform
            .power_state(&target)
            .map(|state| state.name())
            .unwrap_or("-")
    );
}

/// Drain and service all pending guest power requests once.
pub(crate) fn service_power_requests(
    built: &mut BuiltPlatform,
    scheduler: &mut Scheduler,
    ops: &mut dyn PlatformBootOps,
    active_children: &[DomainPath],
) {
    let mut requests = Vec::new();
    for boundary in built.platform.boundaries.iter_mut() {
        match boundary.take_power_requests() {
            Ok(mut drained) => requests.append(&mut drained),
            Err(error) => warn!(
                target: "boot",
                "cannot drain boundary '{}' power requests: {error}",
                boundary.id()
            ),
        }
    }
    for request in requests {
        process_request(request, built, scheduler, ops, active_children);
    }
}

/// Convert a boot-side power action name to the runtime action.
#[allow(dead_code)]
pub(crate) fn action_from_name(name: &str) -> Option<PowerAction> {
    match name {
        "on" => Some(PowerAction::On),
        "off" => Some(PowerAction::Off),
        "suspend" => Some(PowerAction::Suspend),
        "resume" => Some(PowerAction::Resume),
        "reset" => Some(PowerAction::Reset),
        _ => None,
    }
}

/// Boundary side helper kept for diagnostics.
#[allow(dead_code)]
pub(crate) fn peer_side(side: BoundarySideId) -> BoundarySideId {
    side.peer()
}
