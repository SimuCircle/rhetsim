//! Platform power authority (moved from `rhetsim-kit`).
//!
//! The platform owns one [`PowerManager`]. It is the only writer of domain
//! power state and enforces manifest-declared [`PowerGrant`]s. Boundary
//! requests are represented by the boundary id and side; the platform applies
//! the resulting [`PowerTransition`] to execution scopes.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_kit::{
    BoundaryId, BoundarySideId, DomainPath, DomainPowerState, PowerAction, PowerGrant,
};
use std::collections::{BTreeMap, BTreeSet};

/// A validated transition returned by [`PowerManager::begin`].
#[derive(Debug, Clone)]
pub struct PowerTransition {
    /// Target domain.
    pub target: DomainPath,
    /// Requested action.
    pub action: PowerAction,
    /// State before the transition.
    pub from: DomainPowerState,
    /// Final state after a successful transition.
    pub to: DomainPowerState,
}

/// Platform-owned power state and authorization authority.
#[derive(Debug, Clone, Default)]
pub struct PowerManager {
    states: BTreeMap<DomainPath, DomainPowerState>,
    always_on: BTreeSet<DomainPath>,
    grants: Vec<PowerGrant>,
}

impl PowerManager {
    /// Create a manager with every domain initially On.
    pub fn new(
        domains: impl IntoIterator<Item = (DomainPath, bool)>,
        grants: Vec<PowerGrant>,
    ) -> Self {
        let mut states = BTreeMap::new();
        let mut always_on = BTreeSet::new();
        for (path, always) in domains {
            states.insert(path.clone(), DomainPowerState::On);
            if always {
                always_on.insert(path);
            }
        }
        Self {
            states,
            always_on,
            grants,
        }
    }

    /// Create a manager with explicit initial states.
    pub fn with_initial(
        domains: impl IntoIterator<Item = (DomainPath, bool, DomainPowerState)>,
        grants: Vec<PowerGrant>,
    ) -> Self {
        let mut states = BTreeMap::new();
        let mut always_on = BTreeSet::new();
        for (path, always, initial) in domains {
            states.insert(path.clone(), initial);
            if always {
                always_on.insert(path);
            }
        }
        Self {
            states,
            always_on,
            grants,
        }
    }

    /// Current power state of a domain.
    pub fn state(&self, domain: &DomainPath) -> Option<DomainPowerState> {
        self.states.get(domain).copied()
    }

    /// Whether the domain is declared always-on.
    pub fn is_always_on(&self, domain: &DomainPath) -> bool {
        self.always_on.contains(domain)
    }

    /// Declared grants.
    pub fn grants(&self) -> &[PowerGrant] {
        &self.grants
    }

    /// Check that a boundary side is authorized for `action` on `target`.
    pub fn authorize(
        &self,
        boundary: &BoundaryId,
        side: BoundarySideId,
        target: &DomainPath,
        action: PowerAction,
    ) -> RhetResult<()> {
        let allowed = self.grants.iter().any(|grant| {
            &grant.boundary == boundary
                && grant.side == side
                && &grant.target == target
                && grant.actions.contains(&action)
        });
        if allowed {
            Ok(())
        } else {
            Err(RhetError::PermissionDenied(format!(
                "power grant denied for boundary '{}' side {} -> '{}' action {}",
                boundary,
                side.name(),
                target.as_str(),
                action.name()
            )))
        }
    }

    /// Validate a transition without changing any state.
    pub fn validate(
        &self,
        target: &DomainPath,
        action: PowerAction,
    ) -> RhetResult<(DomainPowerState, DomainPowerState)> {
        let from = self
            .states
            .get(target)
            .copied()
            .ok_or_else(|| RhetError::UnitNotFound(format!("domain '{}'", target.as_str())))?;
        if from == DomainPowerState::Transitioning {
            return Err(RhetError::Busy(format!(
                "domain '{}' already has a power transition in progress",
                target.as_str()
            )));
        }
        if action == PowerAction::Off && self.always_on.contains(target) {
            return Err(RhetError::PermissionDenied(format!(
                "domain '{}' is always_on and cannot be powered off",
                target.as_str()
            )));
        }
        let allowed = match action {
            PowerAction::On => matches!(from, DomainPowerState::Off | DomainPowerState::Error),
            PowerAction::Off => {
                matches!(from, DomainPowerState::On | DomainPowerState::Suspended)
            }
            PowerAction::Suspend => from == DomainPowerState::On,
            PowerAction::Resume => from == DomainPowerState::Suspended,
            PowerAction::Reset => matches!(
                from,
                DomainPowerState::On | DomainPowerState::Suspended | DomainPowerState::Error
            ),
        };
        if !allowed {
            return Err(RhetError::InvalidState(format!(
                "domain '{}': {} -> {}",
                target.as_str(),
                from.name(),
                action.name()
            )));
        }
        let to = match action {
            PowerAction::Off => DomainPowerState::Off,
            PowerAction::Suspend => DomainPowerState::Suspended,
            PowerAction::On | PowerAction::Resume | PowerAction::Reset => DomainPowerState::On,
        };
        Ok((from, to))
    }

    /// Validate a transition and mark the target Transitioning.
    pub fn begin(
        &mut self,
        target: &DomainPath,
        action: PowerAction,
    ) -> RhetResult<PowerTransition> {
        let (from, to) = self.validate(target, action)?;
        self.states
            .insert(target.clone(), DomainPowerState::Transitioning);
        Ok(PowerTransition {
            target: target.clone(),
            action,
            from,
            to,
        })
    }

    /// Commit a transition; failures leave the domain in `Error`.
    pub fn finish(&mut self, transition: &PowerTransition, success: bool) {
        self.states.insert(
            transition.target.clone(),
            if success {
                transition.to
            } else {
                DomainPowerState::Error
            },
        );
    }

    /// Forget a domain after it has been unrealized.
    pub fn remove_domain(&mut self, target: &DomainPath) {
        self.states.remove(target);
        self.always_on.remove(target);
    }
}
