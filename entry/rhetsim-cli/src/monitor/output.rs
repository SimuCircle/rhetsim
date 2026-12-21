//! Monitor command submission, event dispatch and terminal output.

use crate::dev_monitor::DevMonitor;
use rhetsim_control::{Audience, CommandOutcome, Session};
use serde_json::{json, Value};
use std::io::Write;

pub(super) fn submit_line(session: &mut Session, line: &str, json: bool) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let mut parts = line.split_whitespace();
    let Some(name) = parts.next() else {
        return;
    };
    let rest: Vec<Value> = parts.map(|arg| json!(arg)).collect();
    let args = if rest.is_empty() {
        Value::Null
    } else {
        Value::Array(rest)
    };
    if let Err(error) = session.submit(Audience::User, name, args) {
        if json {
            println!(
                "{}",
                json!({ "schema_version": 1, "error": error.to_string() })
            );
        } else {
            println!("error: {error}");
        }
    }
}

pub(super) fn print_prompt() {
    print!("(rhetsim) ");
    let _ = std::io::stdout().flush();
}

fn audience_label(audience: Audience) -> &'static str {
    match audience {
        Audience::User => "user",
        Audience::Dev => "dev",
    }
}

pub(crate) fn event_json(event: &rhetsim_control::SessionEvent) -> Value {
    json!({
        "schema_version": 1,
        "event": event.kind,
        "seq": event.seq,
        "step": event.step,
        "audience": audience_label(event.audience),
        "request_id": event.request_id.map(|id| id.0),
        "detail": event.detail,
    })
}

pub(crate) fn dispatch_events(
    events: &[rhetsim_control::SessionEvent],
    dev: Option<&DevMonitor>,
    qmp: Option<&crate::qmp_monitor::QmpMonitor>,
    stdio_json: bool,
) {
    for event in events {
        if let Some(dev) = dev {
            dev.broadcast(event_json(event));
        }
        if let Some(qmp) = qmp {
            if let Some(name) = crate::qmp_monitor::event_name(event.kind) {
                qmp.broadcast_event(name, json!({}));
            }
        }
        if stdio_json && event.audience == Audience::User {
            println!("{}", event_json(event));
        }
    }
}

pub(super) fn print_outcome(outcome: &CommandOutcome, json: bool) {
    if json {
        let response = match &outcome.result {
            Ok(value) => json!({
                "schema_version": 1,
                "request_id": outcome.request_id.0,
                "name": outcome.name,
                "result": value,
            }),
            Err(error) => json!({
                "schema_version": 1,
                "request_id": outcome.request_id.0,
                "name": outcome.name,
                "error": error.to_string(),
            }),
        };
        println!("{response}");
        return;
    }
    match &outcome.result {
        Ok(value) => print_value(value),
        Err(error) => println!("error: {error}"),
    }
}

fn print_value(value: &Value) {
    if let Some(text) = value.as_str() {
        println!("{text}");
        return;
    }
    if let Some(commands) = value.get("commands").and_then(Value::as_array) {
        for command in commands {
            println!(
                "  {:<10} [{}]",
                command["name"].as_str().unwrap_or(""),
                command["audience"].as_str().unwrap_or("")
            );
        }
        return;
    }
    if value.get("attached").is_some() {
        print_list(value);
        return;
    }
    if value.get("evidence").is_some() {
        let state = if value["complete"].as_bool().unwrap_or(false) {
            "complete"
        } else if value.get("digest").is_some() {
            "partial"
        } else {
            "pending"
        };
        println!(
            "evidence: {} ({state})",
            value["evidence"].as_str().unwrap_or("")
        );
        return;
    }
    if value.get("logs").is_some() {
        println!("run_dir: {}", value["run_dir"].as_str().unwrap_or(""));
        for file in value["logs"].as_array().into_iter().flatten() {
            println!("  {}", file.as_str().unwrap_or(""));
        }
        return;
    }
    if value.get("state").is_some() {
        println!(
            "state={} step={} queued={} events_dropped={} now_ns={} label={} run_dir={}",
            value["state"].as_str().unwrap_or(""),
            value["step"],
            value["queued"],
            value["events_dropped"],
            value["now_ns"],
            value["label"].as_str().unwrap_or(""),
            value["run_dir"].as_str().unwrap_or("-")
        );
        return;
    }
    match serde_json::to_string_pretty(value) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
}

fn print_list(value: &Value) {
    if !value["attached"].as_bool().unwrap_or(false) {
        println!("no runtime attached");
        return;
    }
    println!("domains:");
    for domain in value["domains"].as_array().into_iter().flatten() {
        println!(
            "  {:<16} {} units",
            domain["path"].as_str().unwrap_or(""),
            domain["units"]
        );
    }
    println!("scopes:");
    for scope in value["scopes"].as_array().into_iter().flatten() {
        println!(
            "  {:<4} {:<10} {} units ({} exec)",
            scope["id"],
            scope["mode"].as_str().unwrap_or(""),
            scope["units"],
            scope["exec_units"]
        );
    }
    println!(
        "units={} executable={} boundaries={}",
        value["units"], value["executable_units"], value["boundaries"]
    );
}
