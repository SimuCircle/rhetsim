//! Boot-path hotplug slot actions (A7.4b).
//!
//! The realized platform owns the hotplug controller; this module only parses
//! test-only `--slot-action-at` schedules and formats slot completion logs for
//! the boot platform hooks.

use crate::cli::args::ParsedArgs;
use crate::*;
use rhetsim_hotplug::{SlotAction, SlotCompletion, SlotOutcome, SlotSpec};

/// One deterministic scheduled slot action on the boot path.
#[derive(Debug, Clone)]
pub(crate) struct BootSlotAction {
    pub(crate) at_ticks: u64,
    pub(crate) slot: String,
    pub(crate) action: SlotAction,
    /// Stable submission request id.
    pub(crate) request_id: u64,
}

/// Parse repeatable `--slot-action-at MS:SLOT:ACTION` options.
pub(crate) fn parse_slot_actions(
    parsed: &ParsedArgs,
    timebase_hz: u64,
    slots: &[SlotSpec],
) -> Result<Vec<BootSlotAction>, cli::CliError> {
    let mut actions = Vec::new();
    for (index, spec) in parsed.str_all("--slot-action-at").into_iter().enumerate() {
        let mut parts = spec.splitn(3, ':');
        let Some(ms) = parts.next() else {
            return Err(cli::CliError::usage(format!(
                "invalid --slot-action-at '{spec}' (want MS:SLOT:ACTION)"
            )));
        };
        let Some(slot) = parts.next() else {
            return Err(cli::CliError::usage(format!(
                "invalid --slot-action-at '{spec}' (want MS:SLOT:ACTION)"
            )));
        };
        let Some(action) = parts.next() else {
            return Err(cli::CliError::usage(format!(
                "invalid --slot-action-at '{spec}' (want MS:SLOT:ACTION)"
            )));
        };
        let millis: u64 = ms.trim().parse().map_err(|_| {
            cli::CliError::usage(format!("invalid delay '{ms}' in --slot-action-at '{spec}'"))
        })?;
        if !slots.iter().any(|slot_spec| slot_spec.id == slot) {
            return Err(cli::CliError::usage(format!(
                "--slot-action-at references unknown slot '{slot}'"
            )));
        }
        let action = match action {
            "plug" => SlotAction::Plug { template: None },
            "unplug" => SlotAction::Unplug { force: false },
            "power-on" => SlotAction::PowerOn,
            "power-off" => SlotAction::PowerOff,
            "attention-on" => SlotAction::Attention { asserted: true },
            "attention-off" => SlotAction::Attention { asserted: false },
            _ => {
                return Err(cli::CliError::usage(format!(
                    "invalid slot action '{action}' in --slot-action-at '{spec}' \
                     (expected plug|unplug|power-on|power-off|attention-on|attention-off)"
                )));
            }
        };
        actions.push(BootSlotAction {
            at_ticks: millis.saturating_mul(timebase_hz / 1000),
            slot: slot.to_string(),
            action,
            request_id: index as u64 + 1,
        });
    }
    actions.sort_by_key(|action| (action.at_ticks, action.request_id));
    Ok(actions)
}

pub(crate) fn log_completion(completion: &SlotCompletion) {
    let state = &completion.state;
    info!(
        target: "boot",
        "slot.event kind={} slot={} action={} outcome={} forced={} presence={} power={} attention={} state={} detail={}",
        completion.event_kind(),
        completion.slot,
        completion.action,
        match completion.outcome {
            SlotOutcome::Completed => "completed",
            SlotOutcome::Error => "error",
        },
        completion.forced,
        state.presence.name(),
        state.power.name(),
        state.attention.name(),
        state.state.name(),
        completion.detail
    );
}
