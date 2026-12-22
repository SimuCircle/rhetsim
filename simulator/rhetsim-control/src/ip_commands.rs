//! Developer control-plane `ip` commands (CK-IPM1).

use crate::command::{Audience, CommandClass, CommandError, CommandRegistry, TypedCommand};
use crate::session::Session;
use rhetsim_core::sync::RwLockExt;
use serde_json::Value;
use std::path::Path;

fn missing_ip() -> CommandError {
    CommandError::Handler("IP library is not attached to this session".to_string())
}

fn missing_catalog() -> CommandError {
    CommandError::Handler("component catalog is not attached to this session".to_string())
}

fn required_string(args: &Value, keys: &[&str], label: &str) -> Result<String, CommandError> {
    match args {
        Value::String(text) => Ok(text.clone()),
        Value::Array(items) => {
            if items.len() == 1 {
                if let Some(text) = items[0].as_str() {
                    return Ok(text.to_string());
                }
            }
            Err(CommandError::InvalidArgs(format!(
                "{label} requires a single string argument"
            )))
        }
        Value::Object(map) => {
            for key in keys {
                if let Some(text) = map.get(*key).and_then(Value::as_str) {
                    return Ok(text.to_string());
                }
            }
            if keys.contains(&"spec") {
                if let Some(name) = map.get("name").and_then(Value::as_str) {
                    if let Some(version) = map.get("version").and_then(Value::as_str) {
                        return Ok(format!("{name}@{version}"));
                    }
                    return Ok(name.to_string());
                }
            }
            Err(CommandError::InvalidArgs(format!(
                "{label} requires a string '{}' field",
                keys[0]
            )))
        }
        _ => Err(CommandError::InvalidArgs(format!(
            "{label} requires a '{}' argument",
            keys[0]
        ))),
    }
}

fn serialize(value: &impl serde::Serialize) -> Result<Value, CommandError> {
    serde_json::to_value(value).map_err(|error| CommandError::Handler(error.to_string()))
}

struct IpListCommand;

impl TypedCommand for IpListCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "ip list"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: Value) -> Result<Value, CommandError> {
        let ip = session.ip.as_ref().ok_or_else(missing_ip)?;
        ip.list_output()
            .map_err(|error| CommandError::Handler(error.to_string()))
    }
}

struct IpInstallCommand;

impl TypedCommand for IpInstallCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "ip install"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Library
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let path = required_string(&args, &["path", "source"], "ip install")?;
        let ip = session.ip.as_mut().ok_or_else(missing_ip)?;
        let outcome = ip
            .install(Path::new(&path))
            .map_err(|error| CommandError::Handler(error.to_string()))?;
        serialize(&outcome)
    }
}

struct IpRemoveCommand;

impl TypedCommand for IpRemoveCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "ip remove"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Library
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let spec = required_string(&args, &["spec", "name"], "ip remove")?;
        let ip = session.ip.as_mut().ok_or_else(missing_ip)?;
        let record = ip
            .remove(&spec)
            .map_err(|error| CommandError::Handler(error.to_string()))?;
        serialize(&record)
    }
}

struct IpLoadCommand;

impl TypedCommand for IpLoadCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "ip load"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let spec = required_string(&args, &["spec", "name"], "ip load")?;
        let record = {
            let ip = session.ip.as_mut().ok_or_else(missing_ip)?;
            let catalog = session.catalog.as_ref().ok_or_else(missing_catalog)?;
            let mut catalog = catalog.write_or_recover();
            ip.load(&spec, &mut catalog)
                .map_err(|error| CommandError::Handler(error.to_string()))?
        };
        let detail = record.event_detail();
        session.record_event("ip.loaded", detail.clone());
        session.emit_event("ip.loaded", Audience::Dev, Some(detail));
        serialize(&record)
    }
}

struct IpUnloadCommand;

impl TypedCommand for IpUnloadCommand {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "ip unload"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let spec = required_string(&args, &["spec", "name"], "ip unload")?;
        let live_kinds = session.live_unit_kinds();
        let record = {
            let ip = session.ip.as_mut().ok_or_else(missing_ip)?;
            let catalog = session.catalog.as_ref().ok_or_else(missing_catalog)?;
            let mut catalog = catalog.write_or_recover();
            ip.unload(&spec, &live_kinds, &mut catalog)
                .map_err(|error| CommandError::Handler(error.to_string()))?
        };
        let detail = record.event_detail();
        session.record_event("ip.unloaded", detail.clone());
        session.emit_event("ip.unloaded", Audience::Dev, Some(detail));
        serialize(&record)
    }
}

pub(crate) fn register(registry: &mut CommandRegistry) -> Result<(), CommandError> {
    registry.register(IpListCommand)?;
    registry.register(IpInstallCommand)?;
    registry.register(IpRemoveCommand)?;
    registry.register(IpLoadCommand)?;
    registry.register(IpUnloadCommand)?;
    Ok(())
}
