//! QMP pending-request state and request dispatch.

use crate::qmp_monitor::QmpMonitor;
use rhetsim_control::{Audience, Session};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QmpPendingKind {
    Status,
    Stop,
    Cont,
    Powerdown,
    Quit,
}

pub(super) struct QmpPending {
    pub(super) client: u64,
    pub(super) kind: QmpPendingKind,
}

fn qmp_version() -> Value {
    json!({
        "qemu": {"major": 8, "minor": 2, "micro": 0},
        "package": "rhetsim"
    })
}

fn qmp_commands() -> Value {
    let commands = [
        "qmp_capabilities",
        "query-version",
        "query-status",
        "query-commands",
        "stop",
        "cont",
        "quit",
        "system_powerdown",
    ];
    Value::Array(
        commands
            .iter()
            .map(|name| json!({ "name": name }))
            .collect(),
    )
}

pub(super) fn qmp_status_result(value: &Value) -> Value {
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let running = state == "running";
    let status = match state {
        "running" => "running",
        "stopped" | "created" => "paused",
        "destroyed" | "shutting_down" => "shutdown",
        _ => "paused",
    };
    json!({
        "running": running,
        "singlestep": false,
        "status": status,
    })
}

fn submit_qmp_command(
    session: &mut Session,
    qmp: &QmpMonitor,
    client: u64,
    command: &str,
    kind: QmpPendingKind,
    pending: &mut BTreeMap<u64, QmpPending>,
) {
    match session.submit(Audience::Dev, command, Value::Null) {
        Ok(id) => {
            pending.insert(id.0, QmpPending { client, kind });
        }
        Err(error) => qmp.respond_error(client, "GenericError", error.to_string()),
    }
}

pub(super) fn handle_qmp_request(
    session: &mut Session,
    qmp: &QmpMonitor,
    request: crate::qmp_monitor::QmpClientRequest,
    pending: &mut BTreeMap<u64, QmpPending>,
) {
    let client = request.client;
    let execute = request.request.execute.as_str();
    match execute {
        "qmp_capabilities" => qmp.respond_result(client, json!({})),
        "query-version" => qmp.respond_result(client, qmp_version()),
        "query-commands" => qmp.respond_result(client, qmp_commands()),
        "query-status" => submit_qmp_command(
            session,
            qmp,
            client,
            "status",
            QmpPendingKind::Status,
            pending,
        ),
        "stop" => submit_qmp_command(session, qmp, client, "stop", QmpPendingKind::Stop, pending),
        "cont" => submit_qmp_command(session, qmp, client, "run", QmpPendingKind::Cont, pending),
        "system_powerdown" => submit_qmp_command(
            session,
            qmp,
            client,
            "shutdown",
            QmpPendingKind::Powerdown,
            pending,
        ),
        "quit" => submit_qmp_command(
            session,
            qmp,
            client,
            "shutdown",
            QmpPendingKind::Quit,
            pending,
        ),
        "system_reset" => qmp.respond_error(
            client,
            "CommandNotFound",
            "QMP command 'system_reset' is not supported: interactive guest reset is not implemented",
        ),
        other => qmp.respond_error(
            client,
            "CommandNotFound",
            format!("QMP command '{other}' is not supported"),
        ),
    }
}
