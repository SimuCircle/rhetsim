//! Slot step transitions (plug, unplug, power, attention).

use super::controller::{HotplugController, PendingAction, SlotRuntime};
use super::hooks::{attach_child, attention_child, detach_child, power_child, SlotRealizeEnv};
use super::model::{SlotAttention, SlotCompletion, SlotLifecycle, SlotOutcome, SlotPresence};
use rhetsim_core::slot::SlotPowerState;
use rhetsim_core::unit::{QuiesceStatus, RealizeCtx, UnitPowerState};

impl HotplugController {
    pub(super) fn step_plug(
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
                        irq_domains: None,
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

    pub(super) fn step_unplug(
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

    pub(super) fn step_power(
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

    pub(super) fn step_attention(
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
