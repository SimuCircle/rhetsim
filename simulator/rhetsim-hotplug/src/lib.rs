//! Deterministic hotplug slot lifecycle (A7.3a).
//!
//! A [`HotplugController`] owns all manifest-declared slots and their
//! container-owned child units. Mutating requests are accepted at a step
//! boundary and completed by [`HotplugController::step`] on later platform
//! steps. Slots have fixed resources (BDF, INTx, MMIO window), an explicit
//! presence/power/attention state and a single quiesce → detach → unrealize
//! unplug path. A `force` unplug can bypass a stuck quiesce and records the
//! override on the completion.

use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::{QuiesceStatus, RealizeCtx, SlotBinding, Unit, UnitPowerState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use rhetsim_core::slot::{SlotBdf, SlotPowerState, SlotSpec, SlotWindow};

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
    /// Unplug is quiescing.
    Quiescing,
}

impl SlotLifecycle {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Realizing => "realizing",
            Self::Active => "active",
            Self::PoweredOff => "powered_off",
            Self::Quiescing => "quiescing",
        }
    }
}

/// Template reference known to a controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotTemplateSpec {
    /// Template id.
    pub id: String,
    /// Component kind instantiated from the template.
    pub kind: String,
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
    /// Correlated session request id.
    pub request_id: u64,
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
                "unplug" => "slot.unplug.completed",
                "power" => "slot.power.completed",
                "attention" => "slot.attention.completed",
                _ => "slot.completed",
            },
        }
    }
}

/// Environment passed to child realize/hook calls.
pub struct SlotRealizeEnv<'a> {
    /// Deterministic IRQ router visible to the child realize pass.
    pub irq_router: &'a mut IrqRouter,
    /// Unit registry visible to the child realize pass.
    pub registry: &'a UnitRegistry,
    /// Type-erased container resource host (for PCIe, the root complex).
    pub host: Option<&'a mut dyn std::any::Any>,
    /// Domain -> security world lookup for hotplugged units.
    pub world_map: BTreeMap<String, SecurityWorld>,
}

fn slot_binding(spec: &SlotSpec) -> SlotBinding {
    SlotBinding {
        bdf: spec.bdf.map(|bdf| (bdf.bus, bdf.device, bdf.function)),
        intx: spec.intx,
        window: spec.window.map(|window| (window.base, window.size)),
        guest_requests: spec.guest_requests,
    }
}

fn attach_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.slot_endpoint() {
            endpoint
                .attach(host, &binding)
                .map_err(|error| format!("slot '{}' attach: {error}", spec.id))?;
        }
    }
    Ok(())
}

fn detach_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.slot_endpoint() {
            endpoint
                .detach(host, &binding)
                .map_err(|error| format!("slot '{}' detach: {error}", spec.id))?;
        }
    }
    Ok(())
}

fn power_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    on: bool,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let state = if on {
        UnitPowerState::On
    } else {
        UnitPowerState::Off
    };
    child
        .set_power(state)
        .map_err(|error| format!("slot '{}' power {}: {error}", spec.id, state.name()))?;
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.slot_endpoint() {
            if let Err(error) = endpoint.set_power(host, &binding, on) {
                let rollback = if on {
                    UnitPowerState::Off
                } else {
                    UnitPowerState::On
                };
                let _ = child.set_power(rollback);
                return Err(format!(
                    "slot '{}' power {}: {error}",
                    spec.id,
                    state.name()
                ));
            }
        }
    }
    Ok(())
}

fn attention_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    asserted: bool,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.slot_endpoint() {
            endpoint
                .set_attention(host, &binding, asserted)
                .map_err(|error| format!("slot '{}' attention: {error}", spec.id))?;
        }
    }
    Ok(())
}

/// Build one child unit for a slot/template.
pub type SlotChildFactory =
    Box<dyn Fn(&SlotSpec, &SlotTemplateSpec) -> Result<Box<dyn Unit>, String> + Send + Sync>;

#[derive(Clone)]
struct PendingAction {
    request_id: u64,
    action: SlotAction,
    ticks: u64,
}

struct SlotRuntime {
    spec: SlotSpec,
    presence: SlotPresence,
    power: SlotPowerState,
    attention: SlotAttention,
    lifecycle: SlotLifecycle,
    child: Option<Box<dyn Unit>>,
    pending: Option<PendingAction>,
}

impl SlotRuntime {
    fn snapshot(&self) -> SlotSnapshot {
        SlotSnapshot {
            id: self.spec.id.clone(),
            template: self.spec.template.clone(),
            domain: self.spec.domain.clone(),
            bdf: self.spec.bdf,
            intx: self.spec.intx,
            window: self.spec.window,
            presence: self.presence,
            power: self.power,
            attention: self.attention,
            state: self.lifecycle,
            child_kind: self.child.as_ref().map(|child| child.kind().to_string()),
            pending_action: self
                .pending
                .as_ref()
                .map(|pending| pending.action.name().to_string()),
        }
    }

    fn reset_pending(&mut self) {
        self.pending = None;
    }

    fn settle_lifecycle(&mut self) {
        self.lifecycle = match self.presence {
            SlotPresence::Absent => SlotLifecycle::Absent,
            SlotPresence::Present => match self.power {
                SlotPowerState::On => SlotLifecycle::Active,
                SlotPowerState::Off => SlotLifecycle::PoweredOff,
            },
        };
    }
}

/// Deterministic slot lifecycle controller.
pub struct HotplugController {
    slots: BTreeMap<String, SlotRuntime>,
    templates: BTreeMap<String, SlotTemplateSpec>,
    factory: SlotChildFactory,
    timeout_steps: u64,
    guest_request_seq: u64,
}

impl HotplugController {
    /// Build a controller for `slots` over the declared `templates`.
    pub fn new(
        slots: Vec<SlotSpec>,
        templates: Vec<SlotTemplateSpec>,
        factory: SlotChildFactory,
        timeout_steps: u64,
    ) -> Result<Self, String> {
        let mut template_map = BTreeMap::new();
        for template in templates {
            if template_map.insert(template.id.clone(), template).is_some() {
                return Err("duplicate slot template".to_string());
            }
        }
        let mut slot_map = BTreeMap::new();
        for spec in slots {
            if spec.id.trim().is_empty() {
                return Err("slot id must not be empty".to_string());
            }
            if !template_map.contains_key(&spec.template) {
                return Err(format!(
                    "slot '{}' references unknown template '{}'",
                    spec.id, spec.template
                ));
            }
            if !spec.initial_presence && spec.initial_power == SlotPowerState::On {
                return Err(format!(
                    "slot '{}' cannot be absent and powered on",
                    spec.id
                ));
            }
            let presence = if spec.initial_presence {
                SlotPresence::Present
            } else {
                SlotPresence::Absent
            };
            let power = if presence == SlotPresence::Present {
                spec.initial_power
            } else {
                SlotPowerState::Off
            };
            let lifecycle = match (presence, power) {
                (SlotPresence::Absent, _) => SlotLifecycle::Absent,
                (SlotPresence::Present, SlotPowerState::On) => SlotLifecycle::Active,
                (SlotPresence::Present, SlotPowerState::Off) => SlotLifecycle::PoweredOff,
            };
            let runtime = SlotRuntime {
                spec: spec.clone(),
                presence,
                power,
                attention: SlotAttention::Idle,
                lifecycle,
                child: None,
                pending: None,
            };
            if slot_map.insert(spec.id.clone(), runtime).is_some() {
                return Err(format!("duplicate slot id '{}'", spec.id));
            }
        }
        Ok(Self {
            slots: slot_map,
            templates: template_map,
            factory,
            timeout_steps: timeout_steps.max(1),
            guest_request_seq: 0,
        })
    }

    /// Realize children for slots declared initially present.
    pub fn initialize(&mut self, env: &mut SlotRealizeEnv<'_>) -> Result<(), String> {
        let specs: Vec<SlotSpec> = self
            .slots
            .values()
            .filter(|slot| slot.spec.initial_presence)
            .map(|slot| slot.spec.clone())
            .collect();
        for spec in specs {
            let template = self.templates.get(&spec.template).cloned().ok_or_else(|| {
                format!(
                    "slot '{}' references unknown template '{}'",
                    spec.id, spec.template
                )
            })?;
            let mut child = (self.factory)(&spec, &template)
                .map_err(|error| format!("slot '{}' realize: {error}", spec.id))?;
            let mut ctx = RealizeCtx {
                mem_space: None,
                mem_bus: None,
                hart_id: None,
                dma_ports: None,
                translation_domains: None,
                irq_router: &mut *env.irq_router,
                registry: env.registry,
                shared_providers: &[],
                shared_timers: &[],
                world: spec
                    .domain
                    .as_deref()
                    .and_then(|domain| env.world_map.get(domain))
                    .copied()
                    .unwrap_or_default(),
            };
            child
                .realize(&mut ctx)
                .map_err(|error| format!("slot '{}' realize: {error}", spec.id))?;
            if let Err(error) = attach_child(&mut *child, &spec, env) {
                let _ = child.unrealize();
                return Err(error);
            }
            if spec.initial_power == SlotPowerState::On {
                if let Err(error) = power_child(&mut *child, &spec, true, env) {
                    let _ = detach_child(&mut *child, &spec, env);
                    let _ = child.unrealize();
                    return Err(error);
                }
            }
            let slot = self
                .slots
                .get_mut(&spec.id)
                .ok_or_else(|| format!("slot '{}' disappeared", spec.id))?;
            slot.child = Some(child);
        }
        Ok(())
    }

    /// Return snapshots for all slots.
    pub fn snapshot(&self) -> HotplugSnapshot {
        HotplugSnapshot {
            slots: self.slots.values().map(SlotRuntime::snapshot).collect(),
        }
    }

    /// Return one slot snapshot.
    pub fn slot_status(&self, id: &str) -> Option<SlotSnapshot> {
        self.slots.get(id).map(SlotRuntime::snapshot)
    }

    /// Number of declared slots.
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Validate and enqueue one mutating request.
    pub fn submit(&mut self, request: SlotRequest) -> SlotSubmit {
        let action_name = request.action.name().to_string();
        let deny = |reason: String| SlotSubmit {
            accepted: false,
            request_id: request.request_id,
            slot: request.slot.clone(),
            action: action_name.clone(),
            reason: Some(reason),
        };
        let Some(slot) = self.slots.get_mut(&request.slot) else {
            return deny(format!("unknown slot '{}'", request.slot));
        };
        if let Some(pending) = &slot.pending {
            return deny(format!(
                "slot '{}' already has pending action '{}'",
                request.slot,
                pending.action.name()
            ));
        }
        let admit = match &request.action {
            SlotAction::Plug { template } => {
                if slot.presence == SlotPresence::Present {
                    return deny(format!("slot '{}' is already present", request.slot));
                }
                if let Some(template) = template {
                    if template != &slot.spec.template {
                        return deny(format!(
                            "template '{template}' is not declared for slot '{}' (allowed: '{}')",
                            request.slot, slot.spec.template
                        ));
                    }
                }
                slot.lifecycle = SlotLifecycle::Realizing;
                true
            }
            SlotAction::Unplug { .. } => {
                if slot.presence == SlotPresence::Absent {
                    return deny(format!("slot '{}' is absent", request.slot));
                }
                slot.lifecycle = SlotLifecycle::Quiescing;
                true
            }
            SlotAction::PowerOn => {
                if slot.presence == SlotPresence::Absent {
                    return deny(format!("slot '{}' is absent", request.slot));
                }
                if slot.power == SlotPowerState::On {
                    return deny(format!("slot '{}' is already powered on", request.slot));
                }
                true
            }
            SlotAction::PowerOff => {
                if slot.presence == SlotPresence::Absent {
                    return deny(format!("slot '{}' is absent", request.slot));
                }
                if slot.power == SlotPowerState::Off {
                    return deny(format!("slot '{}' is already powered off", request.slot));
                }
                true
            }
            SlotAction::Attention { asserted } => {
                if slot.presence == SlotPresence::Absent {
                    return deny(format!("slot '{}' is absent", request.slot));
                }
                let desired = if *asserted {
                    SlotAttention::Asserted
                } else {
                    SlotAttention::Idle
                };
                if slot.attention == desired {
                    return deny(format!(
                        "slot '{}' attention is already {}",
                        request.slot,
                        desired.name()
                    ));
                }
                true
            }
        };
        debug_assert!(admit);
        slot.pending = Some(PendingAction {
            request_id: request.request_id,
            action: request.action,
            ticks: 0,
        });
        SlotSubmit {
            accepted: true,
            request_id: request.request_id,
            slot: request.slot,
            action: action_name,
            reason: None,
        }
    }

    /// Submit a guest-originated request through the same queue and policy
    /// as platform commands. Guest request ids occupy the high id space.
    pub fn submit_guest(&mut self, slot: &str, action: SlotAction) -> SlotSubmit {
        self.guest_request_seq = self.guest_request_seq.wrapping_add(1);
        let request_id = (1u64 << 63) | self.guest_request_seq;
        self.submit(SlotRequest {
            request_id,
            slot: slot.to_string(),
            action,
        })
    }

    /// Find the slot id owning a fixed endpoint BDF.
    pub fn slot_for_bdf(&self, bdf: (u8, u8, u8)) -> Option<&str> {
        self.slots
            .values()
            .find(|slot| {
                slot.spec
                    .bdf
                    .is_some_and(|value| (value.bus, value.device, value.function) == bdf)
            })
            .map(|slot| slot.spec.id.as_str())
    }

    /// Advance pending slot operations by one deterministic platform step.
    pub fn step(&mut self, env: &mut SlotRealizeEnv<'_>) -> Vec<SlotCompletion> {
        let ids: Vec<String> = self.slots.keys().cloned().collect();
        let mut completions = Vec::new();
        for id in ids {
            let pending = match self.slots.get(&id).and_then(|slot| slot.pending.clone()) {
                Some(pending) => pending,
                None => continue,
            };
            let action = pending.action.clone();
            match action {
                SlotAction::Plug { .. } => {
                    let completion = self.step_plug(&id, pending.request_id, env);
                    if let Some(completion) = completion {
                        completions.push(completion);
                    }
                }
                SlotAction::Unplug { force } => {
                    if let Some(completion) =
                        self.step_unplug(&id, pending.request_id, force, &pending, env)
                    {
                        completions.push(completion);
                    }
                }
                SlotAction::PowerOn => {
                    completions.push(self.step_power(&id, pending.request_id, true, env));
                }
                SlotAction::PowerOff => {
                    completions.push(self.step_power(&id, pending.request_id, false, env));
                }
                SlotAction::Attention { asserted } => {
                    completions.push(self.step_attention(&id, pending.request_id, asserted, env));
                }
            }
            let _ = env;
        }
        completions
    }

    fn step_plug(
        &mut self,
        id: &str,
        request_id: u64,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Option<SlotCompletion> {
        let (spec, template) = {
            let slot = self.slots.get(id)?;
            let template = self.templates.get(&slot.spec.template).cloned()?;
            (slot.spec.clone(), template)
        };
        let built = (self.factory)(&spec, &template);
        let slot = self.slots.get_mut(id)?;
        match built {
            Ok(mut child) => {
                let result = {
                    let mut ctx = RealizeCtx {
                        mem_space: None,
                        mem_bus: None,
                        hart_id: None,
                        dma_ports: None,
                        translation_domains: None,
                        irq_router: &mut *env.irq_router,
                        registry: env.registry,
                        shared_providers: &[],
                        shared_timers: &[],
                        world: slot
                            .spec
                            .domain
                            .as_deref()
                            .and_then(|domain| env.world_map.get(domain))
                            .copied()
                            .unwrap_or_default(),
                    };
                    child.realize(&mut ctx)
                };
                match result {
                    Ok(()) => {
                        if let Err(error) = attach_child(&mut *child, &spec, env) {
                            let _ = child.unrealize();
                            slot.settle_lifecycle();
                            return Some(complete_slot(
                                slot,
                                request_id,
                                "plug",
                                SlotOutcome::Error,
                                format!("attach failed: {error}"),
                                false,
                            ));
                        }
                        slot.child = Some(child);
                        slot.presence = SlotPresence::Present;
                        slot.settle_lifecycle();
                        Some(complete_slot(
                            slot,
                            request_id,
                            "plug",
                            SlotOutcome::Completed,
                            format!("plugged template={} kind={}", template.id, template.kind),
                            false,
                        ))
                    }
                    Err(error) => {
                        slot.settle_lifecycle();
                        Some(complete_slot(
                            slot,
                            request_id,
                            "plug",
                            SlotOutcome::Error,
                            format!("realize failed: {error}"),
                            false,
                        ))
                    }
                }
            }
            Err(error) => {
                slot.settle_lifecycle();
                Some(complete_slot(
                    slot,
                    request_id,
                    "plug",
                    SlotOutcome::Error,
                    format!("instantiate failed: {error}"),
                    false,
                ))
            }
        }
    }

    fn step_unplug(
        &mut self,
        id: &str,
        request_id: u64,
        force: bool,
        pending: &PendingAction,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Option<SlotCompletion> {
        let slot = self.slots.get_mut(id)?;
        let status = slot
            .child
            .as_mut()
            .map(|child| child.quiesce())
            .unwrap_or(QuiesceStatus::Ready);
        let timed_out = pending.ticks + 1 >= self.timeout_steps;
        let finish = status == QuiesceStatus::Ready || force || (timed_out && force);
        if finish {
            let spec = slot.spec.clone();
            if let Some(child) = slot.child.as_mut() {
                if let Err(error) = detach_child(&mut **child, &spec, env) {
                    slot.settle_lifecycle();
                    return Some(complete_slot(
                        slot,
                        request_id,
                        "unplug",
                        SlotOutcome::Error,
                        format!("detach failed: {error}"),
                        force,
                    ));
                }
                if let Err(error) = child.unrealize() {
                    slot.settle_lifecycle();
                    return Some(complete_slot(
                        slot,
                        request_id,
                        "unplug",
                        SlotOutcome::Error,
                        format!("unrealize failed: {error}"),
                        force,
                    ));
                }
                if let Err(error) = child.shutdown() {
                    slot.settle_lifecycle();
                    return Some(complete_slot(
                        slot,
                        request_id,
                        "unplug",
                        SlotOutcome::Error,
                        format!("shutdown failed: {error}"),
                        force,
                    ));
                }
            }
            slot.child = None;
            slot.presence = SlotPresence::Absent;
            slot.power = SlotPowerState::Off;
            slot.attention = SlotAttention::Idle;
            slot.lifecycle = SlotLifecycle::Absent;
            let detail = if status == QuiesceStatus::Ready {
                "unplugged".to_string()
            } else if force {
                format!("forced unplug (quiesce={})", status.name())
            } else {
                "unplugged".to_string()
            };
            return Some(complete_slot(
                slot,
                request_id,
                "unplug",
                SlotOutcome::Completed,
                detail,
                force && status != QuiesceStatus::Ready,
            ));
        }
        if timed_out {
            slot.settle_lifecycle();
            return Some(complete_slot(
                slot,
                request_id,
                "unplug",
                SlotOutcome::Error,
                format!(
                    "quiesce timeout after {} step(s) (quiesce={})",
                    self.timeout_steps,
                    status.name()
                ),
                false,
            ));
        }
        if let Some(pending) = slot.pending.as_mut() {
            pending.ticks += 1;
        }
        None
    }

    fn step_power(
        &mut self,
        id: &str,
        request_id: u64,
        on: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> SlotCompletion {
        let slot = self.slots.get_mut(id).expect("pending slot exists");
        let spec = slot.spec.clone();
        let state = if on {
            UnitPowerState::On
        } else {
            UnitPowerState::Off
        };
        let result = match slot.child.as_mut() {
            Some(child) => power_child(&mut **child, &spec, on, env),
            None => Err("child is not realized".to_string()),
        };
        match result {
            Ok(()) => {
                slot.power = if on {
                    SlotPowerState::On
                } else {
                    SlotPowerState::Off
                };
                slot.settle_lifecycle();
                complete_slot(
                    slot,
                    request_id,
                    "power",
                    SlotOutcome::Completed,
                    format!("power {}", slot.power.name()),
                    false,
                )
            }
            Err(error) => {
                slot.settle_lifecycle();
                complete_slot(
                    slot,
                    request_id,
                    "power",
                    SlotOutcome::Error,
                    format!("power {} failed: {error}", state.name()),
                    false,
                )
            }
        }
    }

    fn step_attention(
        &mut self,
        id: &str,
        request_id: u64,
        asserted: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> SlotCompletion {
        let slot = self.slots.get_mut(id).expect("pending slot exists");
        let spec = slot.spec.clone();
        let result = match slot.child.as_mut() {
            Some(child) => attention_child(&mut **child, &spec, asserted, env),
            None => Err("child is not realized".to_string()),
        };
        match result {
            Ok(()) => {
                slot.attention = if asserted {
                    SlotAttention::Asserted
                } else {
                    SlotAttention::Idle
                };
                slot.settle_lifecycle();
                complete_slot(
                    slot,
                    request_id,
                    "attention",
                    SlotOutcome::Completed,
                    format!("attention {}", slot.attention.name()),
                    false,
                )
            }
            Err(error) => {
                slot.settle_lifecycle();
                complete_slot(
                    slot,
                    request_id,
                    "attention",
                    SlotOutcome::Error,
                    format!("attention failed: {error}"),
                    false,
                )
            }
        }
    }
}

fn complete_slot(
    slot: &mut SlotRuntime,
    request_id: u64,
    action: &str,
    outcome: SlotOutcome,
    detail: String,
    forced: bool,
) -> SlotCompletion {
    slot.reset_pending();
    let state = slot.snapshot();
    SlotCompletion {
        request_id,
        slot: state.id.clone(),
        action: action.to_string(),
        outcome,
        detail,
        forced,
        state,
    }
}
