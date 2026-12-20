//! Hotplug controller state and command/step dispatch.

use super::hooks::{attach_child, detach_child, power_child, SlotChildFactory, SlotRealizeEnv};
use super::model::{
    HotplugSnapshot, SlotAction, SlotAttention, SlotCompletion, SlotLifecycle, SlotPresence,
    SlotRequest, SlotSnapshot, SlotSubmit, SlotTemplateSpec,
};
use rhetsim_core::slot::{SlotPowerState, SlotSpec};
use rhetsim_core::unit::{RealizeCtx, Unit};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) struct PendingAction {
    pub(super) request_id: u64,
    pub(super) action: SlotAction,
    pub(super) ticks: u64,
}

pub(super) struct SlotRuntime {
    pub(super) spec: SlotSpec,
    pub(super) presence: SlotPresence,
    pub(super) power: SlotPowerState,
    pub(super) attention: SlotAttention,
    pub(super) lifecycle: SlotLifecycle,
    pub(super) child: Option<Box<dyn Unit>>,
    pub(super) pending: Option<PendingAction>,
}

impl SlotRuntime {
    pub(super) fn snapshot(&self) -> SlotSnapshot {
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

    pub(super) fn reset_pending(&mut self) {
        self.pending = None;
    }

    pub(super) fn settle_lifecycle(&mut self) {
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
    pub(super) slots: BTreeMap<String, SlotRuntime>,
    pub(super) templates: BTreeMap<String, SlotTemplateSpec>,
    pub(super) factory: SlotChildFactory,
    pub(super) timeout_steps: u64,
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
                irq_domains: None,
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
}
