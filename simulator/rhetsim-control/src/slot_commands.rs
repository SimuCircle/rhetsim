//! Developer control-plane hotplug commands (A7.3a).
//!
//! `slot list|status` query the attached runtime; `slot plug|unplug|power|
//! attention` enqueue mutating requests processed at platform step
//! boundaries. `component add|del` are the topology aliases for plug/unplug
//! on predeclared manifest slots/templates.

use crate::command::{Audience, CommandClass, CommandError, CommandRegistry, TypedCommand};
use crate::session::Session;
use rhetsim_hotplug::{SlotAction, SlotRequest};
use serde_json::Value;

fn missing_slot() -> CommandError {
    CommandError::InvalidArgs("missing slot argument".to_string())
}

fn parse_slot_only(args: &Value, label: &str) -> Result<String, CommandError> {
    match args {
        Value::String(slot) if !slot.is_empty() => Ok(slot.clone()),
        Value::Array(items) if items.len() == 1 => items[0]
            .as_str()
            .filter(|slot| !slot.is_empty())
            .map(str::to_string)
            .ok_or_else(missing_slot),
        Value::Object(map) => map
            .get("slot")
            .or_else(|| map.get("name"))
            .and_then(Value::as_str)
            .filter(|slot| !slot.is_empty())
            .map(str::to_string)
            .ok_or_else(|| CommandError::InvalidArgs(format!("{label} requires a 'slot' field"))),
        _ => Err(CommandError::InvalidArgs(format!(
            "{label} requires a slot argument"
        ))),
    }
}

fn parse_template(args: &Value, label: &str) -> Result<(String, Option<String>), CommandError> {
    match args {
        Value::String(slot) if !slot.is_empty() => Ok((slot.clone(), None)),
        Value::Array(items) => {
            let slot = items
                .first()
                .and_then(Value::as_str)
                .filter(|slot| !slot.is_empty())
                .ok_or_else(missing_slot)?
                .to_string();
            let mut rest = Vec::new();
            for item in &items[1..] {
                if let Some(text) = item.as_str() {
                    rest.push(text.to_string());
                } else {
                    return Err(CommandError::InvalidArgs(format!(
                        "{label} arguments must be strings"
                    )));
                }
            }
            if rest.len() > 1 {
                return Err(CommandError::InvalidArgs(format!(
                    "{label} accepts at most one template argument"
                )));
            }
            Ok((slot, rest.into_iter().next()))
        }
        Value::Object(map) => {
            let slot = parse_slot_only(args, label)?;
            let template = map
                .get("template")
                .and_then(Value::as_str)
                .map(str::to_string);
            Ok((slot, template))
        }
        _ => Err(CommandError::InvalidArgs(format!(
            "{label} requires a slot argument"
        ))),
    }
}

fn parse_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::String(text) => match text.as_str() {
            "true" | "on" | "yes" | "1" | "force" | "--force" => Some(true),
            "false" | "off" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn parse_force(args: &Value, label: &str) -> Result<(String, bool), CommandError> {
    match args {
        Value::String(slot) if !slot.is_empty() => Ok((slot.clone(), false)),
        Value::Array(items) => {
            let slot = items
                .first()
                .and_then(Value::as_str)
                .filter(|slot| !slot.is_empty())
                .ok_or_else(missing_slot)?
                .to_string();
            if items.len() > 2 {
                return Err(CommandError::InvalidArgs(format!(
                    "{label} accepts ['slot'] or ['slot', 'force']"
                )));
            }
            let force = match items.get(1) {
                None => false,
                Some(value) => parse_bool(value).ok_or_else(|| {
                    CommandError::InvalidArgs(format!("{label}: invalid force argument '{value}'"))
                })?,
            };
            Ok((slot, force))
        }
        Value::Object(map) => {
            let slot = parse_slot_only(args, label)?;
            let force = match map.get("force") {
                None => false,
                Some(value) => parse_bool(value).ok_or_else(|| {
                    CommandError::InvalidArgs(format!(
                        "{label}: 'force' must be a boolean or 'force'"
                    ))
                })?,
            };
            Ok((slot, force))
        }
        _ => Err(CommandError::InvalidArgs(format!(
            "{label} requires a slot argument"
        ))),
    }
}

fn parse_power(args: &Value, label: &str) -> Result<(String, bool), CommandError> {
    let parse_state = |text: &str| match text {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    };
    match args {
        Value::Array(items) => {
            if items.len() != 2 {
                return Err(CommandError::InvalidArgs(format!(
                    "{label} expects [slot, 'on'|'off']"
                )));
            }
            let slot = items[0]
                .as_str()
                .filter(|slot| !slot.is_empty())
                .ok_or_else(missing_slot)?
                .to_string();
            let state = items[1].as_str().and_then(parse_state).ok_or_else(|| {
                CommandError::InvalidArgs(format!("{label}: state must be 'on' or 'off'"))
            })?;
            Ok((slot, state))
        }
        Value::Object(map) => {
            let slot = parse_slot_only(args, label)?;
            let state = map
                .get("state")
                .and_then(Value::as_str)
                .and_then(parse_state)
                .ok_or_else(|| {
                    CommandError::InvalidArgs(format!(
                        "{label} requires a 'state' field of 'on' or 'off'"
                    ))
                })?;
            Ok((slot, state))
        }
        _ => Err(CommandError::InvalidArgs(format!(
            "{label} expects a slot and 'on'|'off'"
        ))),
    }
}

fn parse_attention(args: &Value, label: &str) -> Result<(String, bool), CommandError> {
    let parse_state = |text: &str| match text {
        "assert" | "asserted" | "on" | "true" => Some(true),
        "clear" | "idle" | "off" | "false" => Some(false),
        _ => None,
    };
    match args {
        Value::Array(items) => {
            if items.len() != 2 {
                return Err(CommandError::InvalidArgs(format!(
                    "{label} expects [slot, 'assert'|'clear']"
                )));
            }
            let slot = items[0]
                .as_str()
                .filter(|slot| !slot.is_empty())
                .ok_or_else(missing_slot)?
                .to_string();
            let asserted = items[1]
                .as_bool()
                .or_else(|| items[1].as_str().and_then(parse_state))
                .ok_or_else(|| {
                    CommandError::InvalidArgs(format!("{label}: state must be 'assert' or 'clear'"))
                })?;
            Ok((slot, asserted))
        }
        Value::Object(map) => {
            let slot = parse_slot_only(args, label)?;
            let asserted = if let Some(value) = map.get("asserted") {
                parse_bool(value).ok_or_else(|| {
                    CommandError::InvalidArgs(format!("{label}: 'asserted' must be a boolean"))
                })?
            } else {
                let text = map
                    .get("state")
                    .or_else(|| map.get("attention"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CommandError::InvalidArgs(format!("{label} requires 'asserted' or 'state'"))
                    })?;
                parse_state(text).ok_or_else(|| {
                    CommandError::InvalidArgs(format!("{label}: state must be 'assert' or 'clear'"))
                })?
            };
            Ok((slot, asserted))
        }
        _ => Err(CommandError::InvalidArgs(format!(
            "{label} expects a slot and attention state"
        ))),
    }
}

fn submit(session: &mut Session, slot: String, action: SlotAction) -> Result<Value, CommandError> {
    let request_id = session.active_request_id();
    let submit = session
        .hotplug_submit(SlotRequest {
            request_id,
            slot,
            action,
        })
        .map_err(|error| CommandError::Handler(error.to_string()))?;
    serde_json::to_value(submit).map_err(|error| CommandError::Handler(error.to_string()))
}

fn serialize(value: &impl serde::Serialize) -> Result<Value, CommandError> {
    serde_json::to_value(value).map_err(|error| CommandError::Handler(error.to_string()))
}

struct SlotListCommand;

impl TypedCommand for SlotListCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "slot list"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: Value) -> Result<Value, CommandError> {
        let snapshot = session
            .hotplug_snapshot()
            .ok_or_else(|| CommandError::Handler("manifest declares no hotplug slots".into()))?;
        serialize(&snapshot)
    }
}

struct SlotStatusCommand;

impl TypedCommand for SlotStatusCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "slot status"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let slot = parse_slot_only(&args, "slot status")?;
        let snapshot = session
            .hotplug_snapshot()
            .ok_or_else(|| CommandError::Handler("manifest declares no hotplug slots".into()))?;
        let status = snapshot
            .slots
            .into_iter()
            .find(|entry| entry.id == slot)
            .ok_or_else(|| CommandError::Handler(format!("unknown slot '{slot}'")))?;
        serialize(&status)
    }
}

struct SlotPlugCommand;

impl TypedCommand for SlotPlugCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "slot plug"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let (slot, template) = parse_template(&args, "slot plug")?;
        submit(session, slot, SlotAction::Plug { template })
    }
}

struct SlotUnplugCommand;

impl TypedCommand for SlotUnplugCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "slot unplug"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let (slot, force) = parse_force(&args, "slot unplug")?;
        submit(session, slot, SlotAction::Unplug { force })
    }
}

struct SlotPowerCommand;

impl TypedCommand for SlotPowerCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "slot power"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let (slot, on) = parse_power(&args, "slot power")?;
        submit(
            session,
            slot,
            if on {
                SlotAction::PowerOn
            } else {
                SlotAction::PowerOff
            },
        )
    }
}

struct SlotAttentionCommand;

impl TypedCommand for SlotAttentionCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "slot attention"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let (slot, asserted) = parse_attention(&args, "slot attention")?;
        submit(session, slot, SlotAction::Attention { asserted })
    }
}

struct ComponentAddCommand;

impl TypedCommand for ComponentAddCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "component add"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let (slot, template) = parse_template(&args, "component add")?;
        submit(session, slot, SlotAction::Plug { template })
    }
}

struct ComponentDelCommand;

impl TypedCommand for ComponentDelCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "component del"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let (slot, force) = parse_force(&args, "component del")?;
        submit(session, slot, SlotAction::Unplug { force })
    }
}

pub(crate) fn register(registry: &mut CommandRegistry) -> Result<(), CommandError> {
    registry.register(SlotListCommand)?;
    registry.register(SlotStatusCommand)?;
    registry.register(SlotPlugCommand)?;
    registry.register(SlotUnplugCommand)?;
    registry.register(SlotPowerCommand)?;
    registry.register(SlotAttentionCommand)?;
    registry.register(ComponentAddCommand)?;
    registry.register(ComponentDelCommand)?;
    Ok(())
}
