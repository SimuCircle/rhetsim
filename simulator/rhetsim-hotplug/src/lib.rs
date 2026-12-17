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
use rhetsim_core::unit::{QuiesceStatus, RealizeCtx, SlotBinding, Unit, UnitPowerState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn is_false(value: &bool) -> bool {
    !*value
}

/// PCIe-style bus/device/function address of a slot endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotBdf {
    /// Bus number.
    pub bus: u8,
    /// Device number (0..=31).
    pub device: u8,
    /// Function number (0..=7).
    pub function: u8,
}

/// Fixed MMIO window of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotWindow {
    /// Window base address.
    pub base: u64,
    /// Window size in bytes (must be non-zero).
    pub size: u64,
}

/// Slot power state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotPowerState {
    /// Power is off.
    #[default]
    Off,
    /// Power is on.
    On,
}

impl SlotPowerState {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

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

/// Manifest declaration of one predeclared hotplug slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotSpec {
    /// Stable slot id (for example `pcie0/slot0`).
    pub id: String,
    /// Template id this slot is allowed to instantiate.
    pub template: String,
    /// Domain that owns the slot's bus/IRQ resources (default: root domain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Fixed BDF resource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bdf: Option<SlotBdf>,
    /// Fixed INTx line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intx: Option<u32>,
    /// Fixed MMIO window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<SlotWindow>,
    /// Whether a child is present at platform realization.
    #[serde(default, skip_serializing_if = "is_false")]
    pub initial_presence: bool,
    /// Initial power state when present.
    #[serde(default)]
    pub initial_power: SlotPowerState,
    /// Whether guest-initiated power/attention requests are allowed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub guest_requests: bool,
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

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::error::OmniResult;
    use rhetsim_core::unit::{UnitCaps, UnitId};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Copy)]
    struct Behavior {
        quiesce: QuiesceStatus,
        fail_realize: bool,
        fail_power: bool,
    }

    struct TestUnit {
        id: UnitId,
        behavior: Behavior,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Unit for TestUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }

        fn kind(&self) -> &'static str {
            "test-slot-child"
        }

        fn caps(&self) -> UnitCaps {
            UnitCaps::empty()
        }

        fn realize(&mut self, _ctx: &mut RealizeCtx<'_>) -> OmniResult<()> {
            self.log.lock().unwrap().push("realize".to_string());
            if self.behavior.fail_realize {
                Err(rhetsim_core::error::OmniError::RealizeFailed(
                    "injected realize failure".to_string(),
                ))
            } else {
                Ok(())
            }
        }

        fn unrealize(&mut self) -> OmniResult<()> {
            self.log.lock().unwrap().push("unrealize".to_string());
            Ok(())
        }

        fn quiesce(&mut self) -> QuiesceStatus {
            self.log.lock().unwrap().push("quiesce".to_string());
            self.behavior.quiesce
        }

        fn set_power(&mut self, state: UnitPowerState) -> OmniResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("power:{}", state.name()));
            if self.behavior.fail_power {
                Err(rhetsim_core::error::OmniError::NotSupported(
                    "injected power failure",
                ))
            } else {
                Ok(())
            }
        }

        fn shutdown(&mut self) -> OmniResult<()> {
            self.log.lock().unwrap().push("shutdown".to_string());
            Ok(())
        }
    }

    fn spec(id: &str) -> SlotSpec {
        SlotSpec {
            id: id.to_string(),
            template: "endpoint".to_string(),
            domain: None,
            bdf: Some(SlotBdf {
                bus: 1,
                device: 0,
                function: 0,
            }),
            intx: Some(7),
            window: Some(SlotWindow {
                base: 0x1000_0000,
                size: 0x1000,
            }),
            initial_presence: false,
            initial_power: SlotPowerState::Off,
            guest_requests: false,
        }
    }

    fn controller(
        slots: Vec<SlotSpec>,
        behavior: Behavior,
        timeout: u64,
    ) -> (HotplugController, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let factory_log = Arc::clone(&log);
        let factory: SlotChildFactory = Box::new(move |slot, _template| {
            Ok(Box::new(TestUnit {
                id: UnitId::new(slot.id.clone()),
                behavior,
                log: Arc::clone(&factory_log),
            }))
        });
        let controller = HotplugController::new(
            slots,
            vec![SlotTemplateSpec {
                id: "endpoint".to_string(),
                kind: "test-slot-child".to_string(),
            }],
            factory,
            timeout,
        )
        .expect("controller");
        (controller, log)
    }

    fn env_step(controller: &mut HotplugController) -> Vec<SlotCompletion> {
        let mut irq_router = IrqRouter::new();
        let registry = UnitRegistry::new();
        let mut env = SlotRealizeEnv {
            irq_router: &mut irq_router,
            registry: &registry,
            host: None,
        };
        controller.step(&mut env)
    }

    fn request(id: u64, slot: &str, action: SlotAction) -> SlotRequest {
        SlotRequest {
            request_id: id,
            slot: slot.to_string(),
            action,
        }
    }

    #[test]
    fn plug_power_attention_and_unplug_lifecycle() {
        let behavior = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: false,
            fail_power: false,
        };
        let (mut controller, log) = controller(vec![spec("slot0")], behavior, 3);
        let initial = controller.snapshot();
        assert_eq!(initial.slots.len(), 1);
        assert_eq!(initial.slots[0].presence, SlotPresence::Absent);
        assert_eq!(initial.slots[0].state, SlotLifecycle::Absent);

        let accepted = controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        assert!(accepted.accepted);
        let completions = env_step(&mut controller);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].outcome, SlotOutcome::Completed);
        assert_eq!(completions[0].event_kind(), "slot.plug.completed");
        let status = controller.slot_status("slot0").unwrap();
        assert_eq!(status.presence, SlotPresence::Present);
        assert_eq!(status.state, SlotLifecycle::PoweredOff);
        assert_eq!(status.child_kind.as_deref(), Some("test-slot-child"));

        assert!(
            controller
                .submit(request(2, "slot0", SlotAction::PowerOn))
                .accepted
        );
        let completions = env_step(&mut controller);
        assert_eq!(completions[0].event_kind(), "slot.power.completed");
        let status = controller.slot_status("slot0").unwrap();
        assert_eq!(status.power, SlotPowerState::On);
        assert_eq!(status.state, SlotLifecycle::Active);

        assert!(
            controller
                .submit(request(
                    3,
                    "slot0",
                    SlotAction::Attention { asserted: true }
                ))
                .accepted
        );
        let completions = env_step(&mut controller);
        assert_eq!(completions[0].event_kind(), "slot.attention.completed");
        assert_eq!(
            controller.slot_status("slot0").unwrap().attention,
            SlotAttention::Asserted
        );

        assert!(
            controller
                .submit(request(4, "slot0", SlotAction::Unplug { force: false }))
                .accepted
        );
        let completions = env_step(&mut controller);
        assert_eq!(completions[0].event_kind(), "slot.unplug.completed");
        assert!(!completions[0].forced);
        let status = controller.slot_status("slot0").unwrap();
        assert_eq!(status.presence, SlotPresence::Absent);
        assert_eq!(status.power, SlotPowerState::Off);
        assert_eq!(status.attention, SlotAttention::Idle);
        assert!(status.child_kind.is_none());
        let events = log.lock().unwrap().clone();
        assert_eq!(
            events,
            vec!["realize", "power:on", "quiesce", "unrealize", "shutdown"]
        );
    }

    #[test]
    fn quiesce_timeout_is_deterministic_and_force_records_override() {
        let behavior = Behavior {
            quiesce: QuiesceStatus::Pending,
            fail_realize: false,
            fail_power: false,
        };
        let (mut controller, _log) = controller(vec![spec("slot0")], behavior, 2);
        controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        env_step(&mut controller);
        controller.submit(request(2, "slot0", SlotAction::Unplug { force: false }));
        assert!(env_step(&mut controller).is_empty());
        let completions = env_step(&mut controller);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].outcome, SlotOutcome::Error);
        assert_eq!(completions[0].event_kind(), "slot.error");
        assert!(completions[0].detail.contains("quiesce timeout"));
        assert_eq!(
            controller.slot_status("slot0").unwrap().presence,
            SlotPresence::Present
        );

        controller.submit(request(3, "slot0", SlotAction::Unplug { force: true }));
        let completions = env_step(&mut controller);
        assert_eq!(completions[0].outcome, SlotOutcome::Completed);
        assert!(completions[0].forced);
        assert!(completions[0].detail.contains("forced unplug"));
        assert_eq!(
            controller.slot_status("slot0").unwrap().presence,
            SlotPresence::Absent
        );
    }

    #[test]
    fn denied_requests_validate_preconditions_and_resources() {
        let behavior = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: false,
            fail_power: false,
        };
        let mut slot = spec("slot0");
        slot.initial_presence = true;
        slot.initial_power = SlotPowerState::On;
        let mut controller_raw = controller(vec![slot], behavior, 2);
        {
            let mut irq_router = IrqRouter::new();
            let registry = UnitRegistry::new();
            let mut env = SlotRealizeEnv {
                irq_router: &mut irq_router,
                registry: &registry,
                host: None,
            };
            controller_raw.0.initialize(&mut env).expect("initialize");
        }
        let controller = &mut controller_raw.0;
        assert_eq!(
            controller.slot_status("slot0").unwrap().presence,
            SlotPresence::Present
        );
        let denied = controller.submit(request(1, "missing", SlotAction::Plug { template: None }));
        assert!(!denied.accepted);
        assert!(denied.reason.unwrap().contains("unknown slot"));
        let denied = controller.submit(request(2, "slot0", SlotAction::Plug { template: None }));
        assert!(!denied.accepted);
        assert!(denied.reason.unwrap().contains("already present"));
        let denied = controller.submit(request(
            3,
            "slot0",
            SlotAction::Plug {
                template: Some("other".to_string()),
            },
        ));
        assert!(!denied.accepted);
        let denied = controller.submit(request(4, "slot0", SlotAction::PowerOn));
        assert!(!denied.accepted);
        assert!(denied.reason.unwrap().contains("already powered on"));

        assert!(
            controller
                .submit(request(5, "slot0", SlotAction::PowerOff))
                .accepted
        );
        let denied = controller.submit(request(6, "slot0", SlotAction::Unplug { force: false }));
        assert!(!denied.accepted);
        assert!(denied.reason.unwrap().contains("pending"));
    }

    #[test]
    fn realize_and_power_failures_roll_back_state() {
        let fail_realize = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: true,
            fail_power: false,
        };
        let (mut realize_ctrl, _log) = controller(vec![spec("slot0")], fail_realize, 2);
        realize_ctrl.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        let completions = env_step(&mut realize_ctrl);
        assert_eq!(completions[0].outcome, SlotOutcome::Error);
        assert!(completions[0].detail.contains("realize failed"));
        assert_eq!(
            realize_ctrl.slot_status("slot0").unwrap().presence,
            SlotPresence::Absent
        );

        let fail_power = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: false,
            fail_power: true,
        };
        let (mut power_ctrl, _log) = controller(vec![spec("slot0")], fail_power, 2);
        power_ctrl.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        env_step(&mut power_ctrl);
        power_ctrl.submit(request(2, "slot0", SlotAction::PowerOn));
        let completions = env_step(&mut power_ctrl);
        assert_eq!(completions[0].outcome, SlotOutcome::Error);
        let status = power_ctrl.slot_status("slot0").unwrap();
        assert_eq!(status.power, SlotPowerState::Off);
        assert_eq!(status.state, SlotLifecycle::PoweredOff);
    }
    struct EndpointUnit {
        id: UnitId,
        log: Arc<Mutex<Vec<String>>>,
        fail_attach: bool,
        fail_power: bool,
    }

    impl Unit for EndpointUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }
        fn kind(&self) -> &'static str {
            "test-slot-endpoint"
        }
        fn caps(&self) -> UnitCaps {
            UnitCaps::empty()
        }
        fn realize(&mut self, _ctx: &mut RealizeCtx<'_>) -> OmniResult<()> {
            self.log.lock().unwrap().push("realize".to_string());
            Ok(())
        }
        fn unrealize(&mut self) -> OmniResult<()> {
            self.log.lock().unwrap().push("unrealize".to_string());
            Ok(())
        }
        fn set_power(&mut self, state: UnitPowerState) -> OmniResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("power:{}", state.name()));
            Ok(())
        }
        fn shutdown(&mut self) -> OmniResult<()> {
            self.log.lock().unwrap().push("shutdown".to_string());
            Ok(())
        }
        fn slot_endpoint(&mut self) -> Option<&mut dyn rhetsim_core::unit::SlotEndpoint> {
            Some(self)
        }
    }

    impl rhetsim_core::unit::SlotEndpoint for EndpointUnit {
        fn attach(
            &mut self,
            _host: &mut dyn std::any::Any,
            binding: &SlotBinding,
        ) -> OmniResult<()> {
            self.log.lock().unwrap().push(format!(
                "attach:bdf={:?}:intx={:?}",
                binding.bdf, binding.intx
            ));
            if self.fail_attach {
                return Err(rhetsim_core::error::OmniError::NotSupported(
                    "injected attach failure",
                ));
            }
            Ok(())
        }
        fn detach(
            &mut self,
            _host: &mut dyn std::any::Any,
            _binding: &SlotBinding,
        ) -> OmniResult<()> {
            self.log.lock().unwrap().push("detach".to_string());
            Ok(())
        }
        fn set_power(
            &mut self,
            _host: &mut dyn std::any::Any,
            _binding: &SlotBinding,
            on: bool,
        ) -> OmniResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("endpoint-power:{on}"));
            if self.fail_power && on {
                return Err(rhetsim_core::error::OmniError::NotSupported(
                    "injected endpoint power failure",
                ));
            }
            Ok(())
        }
        fn set_attention(
            &mut self,
            _host: &mut dyn std::any::Any,
            _binding: &SlotBinding,
            asserted: bool,
        ) -> OmniResult<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("endpoint-attention:{asserted}"));
            Ok(())
        }
    }

    fn endpoint_controller(
        _behavior: Behavior,
        fail_attach: bool,
        fail_power: bool,
    ) -> (HotplugController, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let factory_log = Arc::clone(&log);
        let factory: SlotChildFactory = Box::new(move |slot, _template| {
            Ok(Box::new(EndpointUnit {
                id: UnitId::new(slot.id.clone()),
                log: Arc::clone(&factory_log),
                fail_attach,
                fail_power,
            }))
        });
        let controller = HotplugController::new(
            vec![spec("slot0")],
            vec![SlotTemplateSpec {
                id: "endpoint".to_string(),
                kind: "test-slot-endpoint".to_string(),
            }],
            factory,
            2,
        )
        .expect("controller");
        (controller, log)
    }

    fn env_step_with_host(
        controller: &mut HotplugController,
        host: &mut u8,
    ) -> Vec<SlotCompletion> {
        let mut irq_router = IrqRouter::new();
        let registry = UnitRegistry::new();
        let mut env = SlotRealizeEnv {
            irq_router: &mut irq_router,
            registry: &registry,
            host: Some(host),
        };
        controller.step(&mut env)
    }

    #[test]
    fn slot_endpoint_hooks_follow_lifecycle_order() {
        let behavior = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: false,
            fail_power: false,
        };
        let (mut controller, log) = endpoint_controller(behavior, false, false);
        let mut host = 0u8;
        controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        let completions = env_step_with_host(&mut controller, &mut host);
        assert_eq!(completions[0].outcome, SlotOutcome::Completed);
        controller.submit(request(2, "slot0", SlotAction::PowerOn));
        env_step_with_host(&mut controller, &mut host);
        controller.submit(request(
            3,
            "slot0",
            SlotAction::Attention { asserted: true },
        ));
        env_step_with_host(&mut controller, &mut host);
        controller.submit(request(4, "slot0", SlotAction::Unplug { force: false }));
        let completions = env_step_with_host(&mut controller, &mut host);
        assert_eq!(completions[0].outcome, SlotOutcome::Completed);
        let events = log.lock().unwrap().clone();
        assert_eq!(
            events,
            vec![
                "realize",
                "attach:bdf=Some((1, 0, 0)):intx=Some(7)",
                "power:on",
                "endpoint-power:true",
                "endpoint-attention:true",
                "detach",
                "unrealize",
                "shutdown",
            ]
        );
    }

    #[test]
    fn slot_endpoint_failures_roll_back_state() {
        let behavior = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: false,
            fail_power: false,
        };
        let (mut controller, log) = endpoint_controller(behavior, true, false);
        let mut host = 0u8;
        controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        let completions = env_step_with_host(&mut controller, &mut host);
        assert_eq!(completions[0].outcome, SlotOutcome::Error);
        assert!(completions[0].detail.contains("attach failed"));
        let status = controller.slot_status("slot0").unwrap();
        assert_eq!(status.presence, SlotPresence::Absent);
        assert_eq!(status.child_kind, None);
        assert!(log.lock().unwrap().contains(&"unrealize".to_string()));

        let (mut controller, log) = endpoint_controller(behavior, false, true);
        controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
        env_step_with_host(&mut controller, &mut host);
        controller.submit(request(2, "slot0", SlotAction::PowerOn));
        let completions = env_step_with_host(&mut controller, &mut host);
        assert_eq!(completions[0].outcome, SlotOutcome::Error);
        let status = controller.slot_status("slot0").unwrap();
        assert_eq!(status.power, SlotPowerState::Off);
        // Unit power is rolled back after the endpoint rejects the change.
        let events = log.lock().unwrap().clone();
        assert!(events.contains(&"power:on".to_string()));
        assert!(events.contains(&"power:off".to_string()));
        assert!(events.contains(&"endpoint-power:true".to_string()));
    }
    #[test]
    fn guest_requests_use_the_controller_queue_and_policy() {
        let behavior = Behavior {
            quiesce: QuiesceStatus::Ready,
            fail_realize: false,
            fail_power: false,
        };
        let (mut controller, _log) = controller(vec![spec("slot0")], behavior, 2);
        assert_eq!(controller.slot_for_bdf((1, 0, 0)), Some("slot0"));
        assert_eq!(controller.slot_for_bdf((2, 0, 0)), None);
        let denied = controller.submit_guest("slot0", SlotAction::PowerOn);
        assert!(!denied.accepted);
        let plugged = controller.submit_guest("slot0", SlotAction::Plug { template: None });
        assert!(plugged.accepted);
        assert!(plugged.request_id >= (1u64 << 63));
        let completions = env_step(&mut controller);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].request_id, plugged.request_id);
        assert_eq!(completions[0].outcome, SlotOutcome::Completed);
        // Guest requests follow the same pending-slot denial policy.
        assert!(
            controller
                .submit_guest("slot0", SlotAction::PowerOn)
                .accepted
        );
        assert!(
            !controller
                .submit_guest("slot0", SlotAction::PowerOff)
                .accepted
        );
    }
}
