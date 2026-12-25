//! Built-in session command implementations.

use super::*;
use rhetsim_core::sync::MutexExt;

pub fn builtin_registry() -> CommandRegistry {
    let mut registry = CommandRegistry::new();
    registry
        .register(StopCommand)
        .expect("built-in stop command must register");
    registry
        .register(RunCommand)
        .expect("built-in run command must register");
    registry
        .register(ShutdownCommand)
        .expect("built-in shutdown command must register");
    registry
        .register(StatusCommand)
        .expect("built-in status command must register");
    registry
        .register(HelpCommand)
        .expect("built-in help command must register");
    registry
        .register(ConsoleCommand)
        .expect("built-in console command must register");
    registry
        .register(ListCommand)
        .expect("built-in list command must register");
    registry
        .register(LogsCommand)
        .expect("built-in logs command must register");
    registry
        .register(EvidenceCommand)
        .expect("built-in evidence command must register");
    registry
        .register(MetricsCommand)
        .expect("built-in metrics command must register");
    registry
        .register(TimelineCommand)
        .expect("built-in timeline command must register");
    crate::slot_commands::register(&mut registry).expect("built-in slot commands must register");
    registry
}

struct StopCommand;

impl TypedCommand for StopCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "stop"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        session
            .stop()
            .map_err(|error| CommandError::Handler(error.to_string()))?;
        Ok(state_name(session.state()).to_string())
    }
}

struct RunCommand;

impl TypedCommand for RunCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "run"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        session
            .run()
            .map_err(|error| CommandError::Handler(error.to_string()))?;
        Ok(state_name(session.state()).to_string())
    }
}

struct ShutdownCommand;

impl TypedCommand for ShutdownCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "shutdown"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        session
            .shutdown()
            .map_err(|error| CommandError::Handler(error.to_string()))?;
        Ok(state_name(session.state()).to_string())
    }
}

#[derive(Serialize)]
pub struct Status {
    state: &'static str,
    step: u64,
    queued: usize,
    events_dropped: u64,
    now_ns: Option<u64>,
    label: String,
    run_dir: Option<String>,
}

pub struct StatusCommand;

impl TypedCommand for StatusCommand {
    type Args = ();
    type Output = Status;

    fn name(&self) -> &'static str {
        "status"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        Ok(Status {
            state: state_name(session.state()),
            step: session.step(),
            queued: session.queued_commands(),
            events_dropped: session.events_dropped(),
            now_ns: session.now_ns().or(session.last_sim_ns()),
            label: session.label().to_string(),
            run_dir: session
                .run_dir()
                .map(|run_dir| run_dir.root().display().to_string()),
        })
    }
}

pub fn audience_name(audience: Audience) -> &'static str {
    match audience {
        Audience::User => "user",
        Audience::Dev => "dev",
    }
}

pub fn class_name(class: CommandClass) -> &'static str {
    match class {
        CommandClass::Query => "query",
        CommandClass::Lifecycle => "lifecycle",
        CommandClass::Mutating => "mutating",
        CommandClass::Library => "library",
        CommandClass::Console => "console",
    }
}

#[derive(Serialize)]
pub struct HelpEntry {
    name: &'static str,
    audience: &'static str,
    class: &'static str,
}

#[derive(Serialize)]
pub struct Help {
    commands: Vec<HelpEntry>,
}

pub struct HelpCommand;

impl TypedCommand for HelpCommand {
    type Args = ();
    type Output = Help;

    fn name(&self) -> &'static str {
        "help"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        let channel = session.channel();
        let commands = session
            .registry
            .names()
            .into_iter()
            .filter_map(|name| {
                let entry = session.registry.get(name)?;
                channel.allows(entry.audience()).then_some(HelpEntry {
                    name: entry.name(),
                    audience: audience_name(entry.audience()),
                    class: class_name(entry.class()),
                })
            })
            .collect();
        Ok(Help { commands })
    }
}

struct ConsoleCommand;

impl TypedCommand for ConsoleCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "console"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Console
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        if !session.console_available {
            return Err(CommandError::Handler(
                "no guest console is attached to this session".to_string(),
            ));
        }
        Ok("switched to guest console (Ctrl-A c returns to monitor)".to_string())
    }
}

#[derive(Serialize)]
struct ListOutput {
    attached: bool,
    #[serde(flatten)]
    summary: RuntimeSummary,
}

struct ListCommand;

impl TypedCommand for ListCommand {
    type Args = ();
    type Output = ListOutput;

    fn name(&self) -> &'static str {
        "list"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        match session
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.summary())
        {
            Some(summary) => Ok(ListOutput {
                attached: true,
                summary,
            }),
            None => Ok(ListOutput {
                attached: false,
                summary: RuntimeSummary::default(),
            }),
        }
    }
}

#[derive(Serialize)]
struct LogsOutput {
    run_dir: String,
    logs: Vec<String>,
}

struct LogsCommand;

impl TypedCommand for LogsCommand {
    type Args = ();
    type Output = LogsOutput;

    fn name(&self) -> &'static str {
        "logs"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        let Some(run_dir) = session.run_dir() else {
            return Err(CommandError::Handler(
                "no run directory configured".to_string(),
            ));
        };
        let mut logs = Vec::new();
        if let Ok(entries) = std::fs::read_dir(run_dir.logs_dir()) {
            for entry in entries.flatten() {
                if entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
                {
                    if let Ok(name) = entry.file_name().into_string() {
                        logs.push(name);
                    }
                }
            }
        }
        logs.sort();
        Ok(LogsOutput {
            run_dir: run_dir.root().display().to_string(),
            logs,
        })
    }
}

#[derive(Serialize)]
struct EvidenceOutput {
    run_dir: String,
    evidence: String,
    complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    replayable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
}

struct EvidenceCommand;

impl TypedCommand for EvidenceCommand {
    type Args = ();
    type Output = EvidenceOutput;

    fn name(&self) -> &'static str {
        "evidence"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        let Some(run_dir) = session.run_dir() else {
            return Err(CommandError::Handler(
                "no run directory configured".to_string(),
            ));
        };
        let document = run_dir
            .read_evidence_document()
            .map_err(|error| CommandError::Handler(format!("read evidence: {error}")))?;
        let (path, value) = match document {
            Some((path, value)) => (path, Some(value)),
            None => (run_dir.evidence_path(), None),
        };
        let complete = match &value {
            Some(value) => value
                .get("complete")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            None => session.evidence_complete(),
        };
        let replayable = value
            .as_ref()
            .and_then(|value| value.get("replayable"))
            .and_then(Value::as_bool);
        let digest = value
            .as_ref()
            .and_then(|value| value.get("digest"))
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(EvidenceOutput {
            run_dir: run_dir.root().display().to_string(),
            evidence: path.display().to_string(),
            complete,
            replayable,
            digest,
        })
    }
}

struct MetricsCommand;

impl TypedCommand for MetricsCommand {
    type Args = ();
    type Output = Value;

    fn name(&self) -> &'static str {
        "metrics"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        let live = session
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.metrics_snapshot());
        if let Some(bundle) = live {
            if let Some(run_dir) = session.run_dir().cloned() {
                run_dir
                    .write_metrics(&bundle.to_json_pretty())
                    .map_err(|error| CommandError::Handler(format!("write metrics: {error}")))?;
            }
            let document = bundle.document().clone();
            session.metrics = Some(bundle);
            return Ok(document);
        }
        if let Some(bundle) = &session.metrics {
            return Ok(bundle.document().clone());
        }
        if let Some(run_dir) = session.run_dir() {
            let path = run_dir.metrics_path();
            if path.is_file() {
                let text = std::fs::read_to_string(&path)
                    .map_err(|error| CommandError::Handler(format!("read metrics: {error}")))?;
                let document: Value = serde_json::from_str(&text)
                    .map_err(|error| CommandError::Handler(format!("parse metrics: {error}")))?;
                return Ok(document);
            }
        }
        Err(CommandError::Handler(
            "no runtime attached and no metrics snapshot available".to_string(),
        ))
    }
}

struct TimelineCommand;

impl TypedCommand for TimelineCommand {
    type Args = ();
    type Output = Value;

    fn name(&self) -> &'static str {
        "timeline"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        let path = session
            .run_dir()
            .map(|run_dir| run_dir.timeline_path().display().to_string());
        let timeline = session.timeline.lock_or_recover();
        let summary = timeline.summary();
        let events: Vec<Value> = timeline
            .events_in_order()
            .into_iter()
            .map(|event| {
                serde_json::json!({
                    "id": event.id,
                    "seq": event.id,
                    "step": event.step,
                    "time_ns": event.time_ns,
                    "domain_time_ns": event.domain_time_ns,
                    "domain": event.domain.name(),
                    "kind": event.kind,
                    "cause": event.cause,
                    "parent_id": event.cause,
                    "correlation_id": event.correlation_id,
                    "observed": event.observed,
                    "detail": event.detail,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "schema_version": 1,
            "path": path,
            "seed": timeline.seed(),
            "digest_alg": "sha256",
            "digest": timeline.canonical_sha256(),
            "summary": {
                "events": summary.events,
                "canonical": summary.canonical,
                "observed": summary.observed,
            },
            "events": events,
        }))
    }
}
