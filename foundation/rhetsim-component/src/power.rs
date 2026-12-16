//! Domain power state, actions and grants — pure contract types.
//!
//! The platform-side [`PowerManager`] runtime lives in `rhetsim-realizer`;
//! components only consume these value types.

use crate::boundary::{BoundaryId, BoundarySideId};
use crate::registry::DomainPath;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Domain power state (contract §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainPowerState {
    /// No power; no scope activity.
    Off,
    /// Powered; the scope is Running.
    #[default]
    On,
    /// State retained; the scope is Paused.
    Suspended,
    /// Resetting; the scope is Stopped.
    Resetting,
    /// A transition is in progress.
    Transitioning,
    /// Power error; the PowerManager decides how to recover.
    Error,
}

impl DomainPowerState {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Suspended => "suspended",
            Self::Resetting => "resetting",
            Self::Transitioning => "transitioning",
            Self::Error => "error",
        }
    }

    /// Stable 3-bit code used by the guest power-state register.
    pub const fn code(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::On => 1,
            Self::Suspended => 2,
            Self::Resetting => 3,
            Self::Transitioning => 4,
            Self::Error => 5,
        }
    }
}

/// Power action requested by a boundary or the host platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    /// Power on.
    On,
    /// Power off.
    Off,
    /// Suspend execution and retain state.
    Suspend,
    /// Resume from suspend.
    Resume,
    /// Reset the domain and return to On.
    Reset,
}

impl PowerAction {
    /// Stable lower-case name used by manifests, CLI and errors.
    pub fn name(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Suspend => "suspend",
            Self::Resume => "resume",
            Self::Reset => "reset",
        }
    }

    /// Stable 3-bit code used by the guest power-request register.
    pub const fn code(self) -> u8 {
        match self {
            Self::On => 0,
            Self::Off => 1,
            Self::Suspend => 2,
            Self::Resume => 3,
            Self::Reset => 4,
        }
    }

    /// Decode a guest power-request action code.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::On),
            1 => Some(Self::Off),
            2 => Some(Self::Suspend),
            3 => Some(Self::Resume),
            4 => Some(Self::Reset),
            _ => None,
        }
    }
}

/// Manifest authorization for one boundary side to act on one target domain.
#[derive(Debug, Clone)]
pub struct PowerGrant {
    /// Requesting boundary.
    pub boundary: BoundaryId,
    /// Requesting boundary side.
    pub side: BoundarySideId,
    /// Domain that hosts the requesting side view.
    pub requester: DomainPath,
    /// Target domain.
    pub target: DomainPath,
    /// Allowed actions.
    pub actions: BTreeSet<PowerAction>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn power_action_names_are_stable() {
        assert_eq!(PowerAction::On.name(), "on");
        assert_eq!(PowerAction::Off.name(), "off");
        assert_eq!(PowerAction::Suspend.name(), "suspend");
        assert_eq!(PowerAction::Resume.name(), "resume");
        assert_eq!(PowerAction::Reset.name(), "reset");
        assert_eq!(DomainPowerState::On.name(), "on");
        assert_eq!(DomainPowerState::Suspended.name(), "suspended");
        assert_eq!(DomainPowerState::Resetting.name(), "resetting");
        assert_eq!(DomainPowerState::Transitioning.name(), "transitioning");
        assert_eq!(DomainPowerState::Error.name(), "error");
    }

    #[test]
    fn guest_action_and_state_codes_are_stable() {
        for (action, code) in [
            (PowerAction::On, 0),
            (PowerAction::Off, 1),
            (PowerAction::Suspend, 2),
            (PowerAction::Resume, 3),
            (PowerAction::Reset, 4),
        ] {
            assert_eq!(action.code(), code);
            assert_eq!(PowerAction::from_code(code), Some(action));
        }
        assert_eq!(PowerAction::from_code(5), None);
        for (state, code) in [
            (DomainPowerState::Off, 0),
            (DomainPowerState::On, 1),
            (DomainPowerState::Suspended, 2),
            (DomainPowerState::Resetting, 3),
            (DomainPowerState::Transitioning, 4),
            (DomainPowerState::Error, 5),
        ] {
            assert_eq!(state.code(), code);
        }
    }
}
