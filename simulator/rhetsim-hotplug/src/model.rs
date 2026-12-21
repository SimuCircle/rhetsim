//! Public hotplug state, snapshot, action, request, and completion types.

use rhetsim_core::slot::{SlotBdf, SlotPowerState, SlotWindow};
use serde::{Deserialize, Serialize};

/// Slot presence state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotPresence {
    /// No endpoint is present.
    #[default]
    Absent,
    /// Endpoint is physically present.
    Present,
}

impl SlotPresence {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Present => "present",
        }
    }
}

/// Slot attention indicator state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotAttention {
    /// Attention indicator is idle.
    #[default]
    Idle,
    /// Attention indicator is asserted.
    Asserted,
}

impl SlotAttention {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Asserted => "asserted",
        }
    }
}

/// High-level slot lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotLifecycle {
    /// No child realized.
    #[default]
    Absent,
    /// Plug is being realized.
    Realizing,
    /// Present, powered on and active.
    Active,
    /// Present but powered off.
    PoweredOff,
    /// H2 child domain is booting and waiting for its ready gate.
    WaitingReady,
    /// Unplug is quiescing.
    Quiescing,
    /// Unplug is detaching the child's bus resources.
    Detaching,
}

impl SlotLifecycle {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Realizing => "realizing",
            Self::Active => "active",
            Self::PoweredOff => "powered_off",
            Self::WaitingReady => "waiting_ready",
            Self::Quiescing => "quiescing",
            Self::Detaching => "detaching",
        }
    }
}

/// Template reference known to a controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotTemplateSpec {
    /// Template id.
    pub id: String,
    /// Component kind instantiated from the template (`"domain"` for H2).
    pub kind: String,
    /// Whether the template instantiates an H2 child domain.
    #[serde(default)]
    pub domain: bool,
}

/// Snapshot of one slot's state and fixed resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotSnapshot {
    /// Slot id.
    pub id: String,
    /// Declared template id.
    pub template: String,
    /// Bound domain id, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Fixed BDF, if declared.
    pub bdf: Option<SlotBdf>,
    /// Fixed INTx, if declared.
    pub intx: Option<u32>,
    /// Fixed MMIO window, if declared.
    pub window: Option<SlotWindow>,
    /// Presence state.
    pub presence: SlotPresence,
    /// Power state.
    pub power: SlotPowerState,
    /// Attention state.
    pub attention: SlotAttention,
    /// Lifecycle state.
    pub state: SlotLifecycle,
    /// Realized child kind, when present.
    pub child_kind: Option<String>,
    /// Pending accepted action, if any.
    pub pending_action: Option<String>,
}

/// Snapshot of all declared slots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotplugSnapshot {
    /// Slots in deterministic id order.
    pub slots: Vec<SlotSnapshot>,
}

/// Mutating slot request action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotAction {
    /// Plug/instantiate the slot's declared template.
    Plug {
        /// Optional template argument; must match the declared template.
        template: Option<String>,
    },
    /// Quiesce, unrealize and remove the child.
    Unplug {
        /// Bypass a stuck quiesce (recorded on the completion).
        force: bool,
    },
    /// Apply slot power on.
    PowerOn,
    /// Apply slot power off.
    PowerOff,
    /// Set/clear the attention indicator.
    Attention {
        /// Desired indicator state.
        asserted: bool,
    },
}

impl SlotAction {
    /// Stable action name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Plug { .. } => "plug",
            Self::Unplug { .. } => "unplug",
            Self::PowerOn | Self::PowerOff => "power",
            Self::Attention { .. } => "attention",
        }
    }

    /// Canonical success event kind.
    pub fn success_event_kind(&self) -> &'static str {
        match self {
            Self::Plug { .. } => "slot.plug.completed",
            Self::Unplug { .. } => "slot.unplug.completed",
            Self::PowerOn | Self::PowerOff => "slot.power.completed",
            Self::Attention { .. } => "slot.attention.completed",
        }
    }
}

/// One submit request from the control plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotRequest {
    /// Session command request id correlated with completion events.
    pub request_id: u64,
    /// Target slot id.
    pub slot: String,
    /// Requested action.
    pub action: SlotAction,
}

/// Accepted/denied reply returned at command application time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotSubmit {
    /// Whether the request was accepted into the controller queue.
    pub accepted: bool,
    /// Correlated session request id.
    pub request_id: u64,
    /// Target slot id.
    pub slot: String,
    /// Action name.
    pub action: String,
    /// Denial reason when `accepted` is false.
    pub reason: Option<String>,
}

/// Outcome of a processed slot request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotOutcome {
    /// Request completed successfully.
    Completed,
    /// Request failed deterministically.
    Error,
}

/// Completion produced by advancing the slot state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotCompletion {
    /// Correlated session request id; `None` for internal/initial events
    /// (ready/auto-power) that are not tied to a user command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<u64>,
    /// Slot id.
    pub slot: String,
    /// Action name.
    pub action: String,
    /// Completed or error.
    pub outcome: SlotOutcome,
    /// Deterministic human/machine-readable detail.
    pub detail: String,
    /// Whether a force escape path was used.
    pub forced: bool,
    /// Slot state after completion.
    pub state: SlotSnapshot,
}

impl SlotCompletion {
    /// Canonical event kind for this completion.
    pub fn event_kind(&self) -> &'static str {
        match self.outcome {
            SlotOutcome::Error => "slot.error",
            SlotOutcome::Completed => match self.action.as_str() {
                "plug" => "slot.plug.completed",
                "ready" => "slot.ready",
                "unplug" => "slot.unplug.completed",
                "power" => "slot.power.completed",
                "attention" => "slot.attention.completed",
                _ => "slot.completed",
            },
        }
    }
}
