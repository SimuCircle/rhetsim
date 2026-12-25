//! Slot step transitions (plug, unplug, power, attention).

use super::controller::{HotplugController, PendingAction, SlotRuntime};
use super::hooks::SlotRealizeEnv;
use super::model::{SlotAttention, SlotCompletion, SlotLifecycle, SlotOutcome, SlotPresence};
use super::ready::ReadyPoll;
use rhetsim_core::error::OrchestrationError;
use rhetsim_core::slot::SlotPowerState;
use rhetsim_core::unit::QuiesceStatus;

fn cleanup_child(
    child: &mut dyn super::container::HotplugContainer,
    spec: &rhetsim_core::slot::SlotSpec,
    env: Option<&mut SlotRealizeEnv<'_>>,
) {
    if let Some(env) = env {
        let _ = child.detach(spec, env);
    }
    let _ = child.unrealize(spec);
    let _ = child.shutdown(spec);
}

impl HotplugController {
    pub(super) fn step_plug(
        &mut self,
        id: &str,
        request_id: Option<u64>,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Vec<SlotCompletion> {
        let (spec, template) = {
            let Some(slot) = self.slots.get(id) else {
                return Vec::new();
            };
            let Some(template) = self.templates.get(&slot.spec.template).cloned() else {
                return Vec::new();
            };
            (slot.spec.clone(), template)
        };
        let Some(slot) = self.slots.get_mut(id) else {
            return Vec::new();
        };
        let was_waiting_ready = slot.lifecycle == SlotLifecycle::WaitingReady;
        if slot.child.is_none() {
            let built = (self.factory)(&spec, &template);
            let mut child = match built {
                Ok(child) => child,
                Err(error) => {
                    slot.settle_lifecycle();
                    return vec![complete_slot(
                        slot,
                        request_id,
                        "plug",
                        SlotOutcome::Error,
                        format!("instantiate failed: {error}"),
                        false,
                    )];
                }
            };
            if let Err(error) = child.prepare(&spec) {
                let _ = child.shutdown(&spec);
                slot.settle_lifecycle();
                return vec![complete_slot(
                    slot,
                    request_id,
                    "plug",
                    SlotOutcome::Error,
                    format!("prepare failed: {error}"),
                    false,
                )];
            }
            if let Err(error) = child.realize(&spec, env) {
                let _ = child.unrealize(&spec);
                let _ = child.shutdown(&spec);
                slot.settle_lifecycle();
                return vec![complete_slot(
                    slot,
                    request_id,
                    "plug",
                    SlotOutcome::Error,
                    format!("realize failed: {error}"),
                    false,
                )];
            }
            slot.child = Some(child);
        }
        let poll = match slot
            .child
            .as_mut()
            .expect("plug child exists")
            .poll_ready(&spec, env)
        {
            Ok(poll) => poll,
            Err(error) => {
                let mut child = slot.child.take().expect("plug child exists");
                cleanup_child(&mut *child, &spec, Some(env));
                slot.settle_lifecycle();
                return vec![complete_slot(
                    slot,
                    request_id,
                    "plug",
                    SlotOutcome::Error,
                    format!("ready failed: {error}"),
                    false,
                )];
            }
        };
        match poll {
            ReadyPoll::Pending => {
                slot.lifecycle = SlotLifecycle::WaitingReady;
                Vec::new()
            }
            ReadyPoll::Timeout => {
                let mut child = slot.child.take().expect("plug child exists");
                cleanup_child(&mut *child, &spec, Some(env));
                slot.settle_lifecycle();
                vec![complete_slot(
                    slot,
                    request_id,
                    "plug",
                    SlotOutcome::Error,
                    "ready timeout".to_string(),
                    false,
                )]
            }
            ReadyPoll::Ready => {
                let ready_state = if was_waiting_ready {
                    Some(slot.snapshot())
                } else {
                    None
                };
                if let Err(error) = slot
                    .child
                    .as_mut()
                    .expect("plug child exists")
                    .attach(&spec, env)
                {
                    let mut child = slot.child.take().expect("plug child exists");
                    cleanup_child(&mut *child, &spec, Some(env));
                    slot.settle_lifecycle();
                    return vec![complete_slot(
                        slot,
                        request_id,
                        "plug",
                        SlotOutcome::Error,
                        format!("attach failed: {error}"),
                        false,
                    )];
                }
                let auto_power = request_id.is_none() && spec.initial_power == SlotPowerState::On;
                if auto_power {
                    if let Err(error) = slot
                        .child
                        .as_mut()
                        .expect("plug child exists")
                        .power(&spec, true, env)
                    {
                        let mut child = slot.child.take().expect("plug child exists");
                        cleanup_child(&mut *child, &spec, Some(env));
                        slot.settle_lifecycle();
                        return vec![complete_slot(
                            slot,
                            request_id,
                            "plug",
                            SlotOutcome::Error,
                            format!("power failed: {error}"),
                            false,
                        )];
                    }
                    slot.power = SlotPowerState::On;
                }
                slot.presence = SlotPresence::Present;
                slot.settle_lifecycle();
                let kind = slot
                    .child
                    .as_ref()
                    .map(|child| child.child_kind())
                    .unwrap_or_default();
                let mut completions = Vec::new();
                if let Some(state) = ready_state {
                    completions.push(SlotCompletion {
                        request_id,
                        slot: state.id.clone(),
                        action: "ready".to_string(),
                        outcome: SlotOutcome::Completed,
                        detail: "domain ready".to_string(),
                        forced: false,
                        state,
                    });
                }
                completions.push(complete_slot(
                    slot,
                    request_id,
                    "plug",
                    SlotOutcome::Completed,
                    format!("plugged template={} kind={kind}", template.id),
                    false,
                ));
                completions
            }
        }
    }

    pub(super) fn step_unplug(
        &mut self,
        id: &str,
        request_id: Option<u64>,
        force: bool,
        pending: &PendingAction,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Option<SlotCompletion> {
        let slot = self.slots.get_mut(id)?;
        let spec = slot.spec.clone();
        let status = slot
            .child
            .as_mut()
            .map(|child| child.quiesce(&spec))
            .unwrap_or(QuiesceStatus::Ready);
        let timeout_steps = spec.effective_quiesce_timeout(self.timeout_steps);
        let timed_out = pending.ticks + 1 >= timeout_steps;
        let finish = status == QuiesceStatus::Ready || force;
        if finish {
            if slot.lifecycle != SlotLifecycle::Detaching
                && slot
                    .child
                    .as_ref()
                    .is_some_and(|child| child.needs_detach_step())
            {
                slot.lifecycle = SlotLifecycle::Detaching;
                return None;
            }
            if slot.power != SlotPowerState::Off {
                if let Some(child) = slot.child.as_mut() {
                    if let Err(error) = child.power(&spec, false, env) {
                        slot.settle_lifecycle();
                        return Some(complete_slot(
                            slot,
                            request_id,
                            "unplug",
                            SlotOutcome::Error,
                            format!("power off failed: {error}"),
                            force,
                        ));
                    }
                }
                slot.power = SlotPowerState::Off;
            }
            let mut failure: Option<String> = None;
            if let Some(child) = slot.child.as_mut() {
                if let Err(error) = child.before_detach(&spec, env) {
                    failure = Some(format!("stop failed: {error}"));
                } else if let Err(error) = child.detach(&spec, env) {
                    failure = Some(format!("detach failed: {error}"));
                } else if let Err(error) = child.unrealize(&spec) {
                    failure = Some(format!("unrealize failed: {error}"));
                } else if let Err(error) = child.shutdown(&spec) {
                    failure = Some(format!("shutdown failed: {error}"));
                }
            }
            if let Some(error) = failure {
                slot.settle_lifecycle();
                return Some(complete_slot(
                    slot,
                    request_id,
                    "unplug",
                    SlotOutcome::Error,
                    error,
                    force,
                ));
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
                    timeout_steps,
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
        request_id: Option<u64>,
        on: bool,
        pending: &PendingAction,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Option<SlotCompletion> {
        let slot = self.slots.get_mut(id)?;
        let spec = slot.spec.clone();
        if !on {
            let status = slot
                .child
                .as_mut()
                .map(|child| child.quiesce(&spec))
                .unwrap_or(QuiesceStatus::Ready);
            if status != QuiesceStatus::Ready {
                let timeout_steps = spec.effective_quiesce_timeout(self.timeout_steps);
                let timed_out = pending.ticks + 1 >= timeout_steps;
                if timed_out {
                    slot.settle_lifecycle();
                    return Some(complete_slot(
                        slot,
                        request_id,
                        "power",
                        SlotOutcome::Error,
                        format!(
                            "power off quiesce timeout after {} step(s) (quiesce={})",
                            timeout_steps,
                            status.name()
                        ),
                        false,
                    ));
                }
                if let Some(pending) = slot.pending.as_mut() {
                    pending.ticks += 1;
                }
                return None;
            }
        }
        let state = if on {
            rhetsim_core::unit::UnitPowerState::On
        } else {
            rhetsim_core::unit::UnitPowerState::Off
        };
        let result = match slot.child.as_mut() {
            Some(child) => child.power(&spec, on, env),
            None => Err(OrchestrationError::invalid_state("child is not realized")),
        };
        match result {
            Ok(()) => {
                slot.power = if on {
                    SlotPowerState::On
                } else {
                    SlotPowerState::Off
                };
                slot.settle_lifecycle();
                Some(complete_slot(
                    slot,
                    request_id,
                    "power",
                    SlotOutcome::Completed,
                    format!("power {}", slot.power.name()),
                    false,
                ))
            }
            Err(error) => {
                slot.settle_lifecycle();
                Some(complete_slot(
                    slot,
                    request_id,
                    "power",
                    SlotOutcome::Error,
                    format!("power {} failed: {error}", state.name()),
                    false,
                ))
            }
        }
    }

    pub(super) fn step_attention(
        &mut self,
        id: &str,
        request_id: Option<u64>,
        asserted: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> SlotCompletion {
        let slot = self.slots.get_mut(id).expect("pending slot exists");
        let spec = slot.spec.clone();
        let result = match slot.child.as_mut() {
            Some(child) => child.attention(&spec, asserted, env),
            None => Err(OrchestrationError::invalid_state("child is not realized")),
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
    request_id: Option<u64>,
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
