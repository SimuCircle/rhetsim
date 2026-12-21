//! Deterministic hotplug slot lifecycle (A7.3a).
//!
//! A [`HotplugController`] owns all manifest-declared slots and their
//! container-owned child units. Mutating requests are accepted at a step
//! boundary and completed by [`HotplugController::step`] on later platform
//! steps. Slots have fixed resources (BDF, INTx, MMIO window), an explicit
//! presence/power/attention state and a single quiesce → detach → unrealize
//! unplug path. A `force` unplug can bypass a stuck quiesce and records the
//! override on the completion.

mod container;
mod controller;
mod hooks;
mod model;
mod ready;
mod steps;

pub use container::{HotplugContainer, UnitContainer};
pub use controller::HotplugController;
pub use hooks::{SlotChildFactory, SlotRealizeEnv};
pub use model::{
    HotplugSnapshot, SlotAction, SlotAttention, SlotCompletion, SlotLifecycle, SlotOutcome,
    SlotPresence, SlotRequest, SlotSnapshot, SlotSubmit, SlotTemplateSpec,
};
pub use ready::{ReadyGate, ReadyPoll};
pub use rhetsim_core::slot::{SlotBdf, SlotPowerState, SlotSpec, SlotWindow};
