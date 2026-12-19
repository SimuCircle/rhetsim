use rhetsim_control::checker::CheckerBundle;
use rhetsim_control::command::Audience;
use rhetsim_control::command::CommandClass;
use rhetsim_control::command::CommandRegistry;
use rhetsim_control::command::{CommandError, TypedCommand};
use rhetsim_control::evidence::EvidenceMetadata;
use rhetsim_control::metrics::MetricsBundle;
use rhetsim_control::run_dir::RunDir;
use rhetsim_control::session::commands::{HelpCommand, StatusCommand};
use rhetsim_control::session::*;
use serde_json::json;
use serde_json::Value;

struct Mutate;

impl TypedCommand for Mutate {
    type Args = ();
    type Output = &'static str;

    fn name(&self) -> &'static str {
        "mutate"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Mutating
    }

    fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        Ok("mutated")
    }
}

struct Query;

impl TypedCommand for Query {
    type Args = ();
    type Output = &'static str;

    fn name(&self) -> &'static str {
        "query"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        Ok("ok")
    }
}

struct DevQuery;

impl TypedCommand for DevQuery {
    type Args = ();
    type Output = &'static str;

    fn name(&self) -> &'static str {
        "dev-query"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        Ok("ok")
    }
}

fn session_with(commands: impl FnOnce(&mut CommandRegistry)) -> Session {
    let mut registry = CommandRegistry::new();
    commands(&mut registry);
    Session::new(registry)
}

#[test]
fn audience_is_enforced_at_submit() {
    let mut session = session_with(|registry| registry.register(DevQuery).unwrap());
    assert!(matches!(
        session.submit(Audience::User, "dev-query", Value::Null),
        Err(CommandError::AudienceDenied { .. })
    ));
    assert!(session
        .submit(Audience::Dev, "dev-query", Value::Null)
        .is_ok());
}

#[test]
fn queue_order_and_created_admission() {
    let mut session = session_with(|registry| {
        registry.register(Mutate).unwrap();
        registry.register(Query).unwrap();
    });
    let first = session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    let second = session
        .submit(Audience::User, "query", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].request_id, first);
    assert!(matches!(
        outcomes[0].result,
        Err(CommandError::AdmissionDenied { .. })
    ));
    assert_eq!(outcomes[1].request_id, second);
    assert!(outcomes[1].result.is_ok());
}

#[test]
fn mutating_is_admitted_when_running() {
    let mut session = session_with(|registry| registry.register(Mutate).unwrap());
    session.run();
    session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(outcomes[0].result.is_ok());
}

#[test]
fn mutating_is_aborted_after_shutdown() {
    let mut session = session_with(|registry| registry.register(Mutate).unwrap());
    session.run();
    session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    session.shutdown();
    let outcomes = session.drain_commands();
    assert!(matches!(
        outcomes[0].result,
        Err(CommandError::Aborted { .. })
    ));
}

#[test]
fn lifecycle_commands_transition_and_status_queries() {
    let mut session = Session::with_builtins();
    // The CLI starts a session before accepting monitor commands.
    session.run();
    assert_eq!(session.state(), SessionState::Running);

    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.drain_commands();
    assert_eq!(session.state(), SessionState::Stopped);

    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.drain_commands();
    assert_eq!(session.state(), SessionState::Running);

    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.drain_commands();
    let outcome = session
        .submit(Audience::User, "status", Value::Null)
        .map(|_| session.drain_commands())
        .unwrap();
    assert_eq!(
        outcome[0].result.as_ref().unwrap()["state"],
        json!("stopped")
    );

    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.drain_commands();
    assert_eq!(session.state(), SessionState::Destroyed);
}

#[test]
fn events_are_recorded_at_the_current_step() {
    let mut session = Session::with_builtins();
    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.advance_step();
    assert!(session.events().iter().all(|event| event.step == 1));
    let events = session.take_events();
    assert!(!events.is_empty());
    assert!(events[0].seq <= events.last().unwrap().seq);
}

struct MockRuntime {
    steps: std::sync::Arc<std::sync::atomic::AtomicU64>,
    now: u64,
    started: bool,
}

impl SessionRuntime for MockRuntime {
    fn start(&mut self) -> Result<(), String> {
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.started = false;
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, String> {
        if !self.started {
            return Err("runtime is not started".to_string());
        }
        self.steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.now += budget_ns;
        Ok(budget_ns)
    }

    fn now_ns(&self) -> u64 {
        self.now
    }

    fn reset_requested(&mut self) -> bool {
        false
    }

    fn summary(&self) -> Option<RuntimeSummary> {
        Some(RuntimeSummary {
            domains: vec![DomainSummary {
                path: "/".to_string(),
                units: 1,
            }],
            units: 1,
            executable_units: 1,
            scopes: vec![ScopeSummary {
                id: 0,
                mode: "single".to_string(),
                units: 1,
                exec_units: 1,
            }],
            boundaries: 1,
        })
    }
}

#[test]
fn tick_runs_only_while_running() {
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::clone(&steps),
        now: 0,
        started: false,
    }));
    session.run();
    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 1);

    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(session.state(), SessionState::Stopped);

    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 1);

    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(session.now_ns(), Some(20));
}

#[test]
fn shutdown_drops_the_runtime() {
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(MockRuntime {
        steps,
        now: 0,
        started: false,
    }));
    session.run();
    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    assert_eq!(session.now_ns(), None);
}

struct TempPath(std::path::PathBuf);

impl TempPath {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rhetsim-control-test-{}-{tag}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn help_names(outcome: &CommandOutcome) -> Vec<String> {
    outcome.result.as_ref().unwrap()["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect()
}

fn test_metadata() -> EvidenceMetadata {
    let mut metadata = EvidenceMetadata {
        manifest_digest: Some(rhetsim_core::digest::sha256_prefixed(b"manifest")),
        source: Some("manifest".to_string()),
        backend: Some("platform".to_string()),
        seed: 9,
        checker_mode: Some("warn".to_string()),
        run_time_ns: None,
        quantum_ns: None,
        replayable: true,
        component_pins: std::collections::BTreeMap::new(),
        env: std::collections::BTreeMap::new(),
    };
    metadata
        .component_pins
        .insert("rhetsim".to_string(), "abc123".to_string());
    metadata
}

#[test]
fn shutdown_writes_minimal_evidence() {
    let temp = TempPath::new("evidence");
    let mut session = Session::with_builtins();
    session.set_label("demo manifest");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    std::fs::write(run_dir.logs_dir().join("guest.log"), b"hello").unwrap();

    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.run();
    session.tick(10).unwrap();

    session
        .submit(Audience::User, "status", Value::Null)
        .unwrap();
    let outcomes = session.tick(10).unwrap();
    let status = outcomes[0].result.as_ref().unwrap();
    assert_eq!(status["now_ns"], json!(10));
    assert_eq!(
        status["run_dir"],
        json!(run_dir.root().display().to_string())
    );

    session.submit(Audience::User, "logs", Value::Null).unwrap();
    let outcomes = session.tick(10).unwrap();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["logs"][0],
        json!("guest.log")
    );

    session
        .submit(Audience::User, "evidence", Value::Null)
        .unwrap();
    let outcomes = session.tick(10).unwrap();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["complete"],
        json!(false)
    );

    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);

    let evidence_path = run_dir.evidence_path();
    let text = std::fs::read_to_string(&evidence_path).unwrap();
    let evidence: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(evidence["schema_version"], json!(1));
    assert_eq!(evidence["manifest"]["name"], json!("demo manifest"));
    assert_eq!(evidence["session"]["state"], json!("destroyed"));
    assert_eq!(evidence["session"]["steps"], json!(5));
    assert_eq!(evidence["session"]["simulated_ns"], json!(40));
    assert_eq!(evidence["session"]["command_count"], json!(4));
    assert_eq!(evidence["session"]["exit_status"], json!("ok"));
    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["replayable"], json!(true));
    assert_eq!(evidence["digest_alg"], json!("sha256"));
    assert_eq!(
        evidence["manifest"]["digest"],
        json!(rhetsim_core::digest::sha256_prefixed(b"manifest"))
    );
    assert_eq!(evidence["replay"]["seed"], json!(9));
    let digest = evidence["digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"), "{digest}");
    let mut body = evidence.clone();
    let object = body.as_object_mut().unwrap();
    object.remove("digest");
    object.remove("digest_alg");
    object.remove("observed");
    assert_eq!(digest, rhetsim_control::evidence::canonical_sha256(&body));
    let artifacts = evidence["artifacts"].as_array().unwrap();
    let guest = artifacts
        .iter()
        .find(|artifact| artifact["path"] == "logs/guest.log")
        .expect("guest log artifact");
    assert_eq!(guest["bytes"], json!(5));
    assert_eq!(
        guest["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(b"hello"))
    );
    assert!(artifacts
        .iter()
        .any(|artifact| artifact["path"] == "report.md"));
    assert!(run_dir.report_path().is_file());
    assert!(!run_dir.root().join("evidence.json.tmp").exists());
    assert!(!run_dir.root().join("report.md.tmp").exists());

    session.finalize_evidence().unwrap();
    assert_eq!(std::fs::read_to_string(&evidence_path).unwrap(), text);

    session
        .submit(Audience::User, "evidence", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["complete"],
        json!(true)
    );
}

#[test]
fn partial_evidence_is_written_on_abort_and_stop_does_not_finalize() {
    let temp = TempPath::new("partial-evidence");
    let mut session = Session::with_builtins();
    session.set_label("aborted manifest");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.run();
    session.tick(10).unwrap();
    session.stop();
    assert!(!run_dir.evidence_path().exists(), "stop must not finalize");

    session.set_exit_code(1);
    let path = session
        .finalize_partial_evidence()
        .unwrap()
        .expect("partial evidence path");
    assert_eq!(path, run_dir.evidence_path());
    let evidence: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(evidence["complete"], json!(false));
    assert_eq!(evidence["session"]["state"], json!("stopped"));
    assert_eq!(evidence["session"]["exit_code"], json!(1));
    assert_eq!(evidence["session"]["exit_status"], json!("partial"));
    assert_eq!(evidence["replayable"], json!(true));

    session
        .submit(Audience::User, "evidence", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["complete"],
        json!(false)
    );

    session.shutdown();
    session.set_exit_code(0);
    session.finalize_evidence().unwrap();
    let evidence: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["session"]["state"], json!("destroyed"));
    assert_eq!(evidence["session"]["exit_status"], json!("ok"));
}

#[test]
fn help_filters_commands_by_channel() {
    let mut session = session_with(|registry| {
        registry.register(HelpCommand).unwrap();
        registry.register(StatusCommand).unwrap();
        registry.register(DevQuery).unwrap();
    });
    session.submit(Audience::User, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let user = help_names(&outcomes[0]);
    assert!(user.contains(&"status".to_string()));
    assert!(user.contains(&"help".to_string()));
    assert!(!user.contains(&"dev-query".to_string()));

    session.submit(Audience::Dev, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    assert!(help_names(&outcomes[0]).contains(&"dev-query".to_string()));
}

#[test]
fn list_reports_attached_runtime() {
    let mut session = Session::with_builtins();
    session.submit(Audience::User, "list", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["attached"],
        json!(false)
    );

    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.submit(Audience::User, "list", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let list = outcomes[0].result.as_ref().unwrap();
    assert_eq!(list["attached"], json!(true));
    assert_eq!(list["domains"][0]["path"], json!("/"));
    assert_eq!(list["scopes"][0]["id"], json!(0));
    assert_eq!(list["boundaries"], json!(1));
}

#[test]
fn console_requires_an_attached_console() {
    let mut session = Session::with_builtins();
    session.run();
    session
        .submit(Audience::User, "console", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(matches!(outcomes[0].result, Err(CommandError::Handler(_))));

    session.set_console_available(true);
    session
        .submit(Audience::User, "console", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap(),
        &json!("switched to guest console (Ctrl-A c returns to monitor)")
    );
    session.stop();
    session
        .submit(Audience::User, "console", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(matches!(
        outcomes[0].result,
        Err(CommandError::AdmissionDenied { .. })
    ));
}

#[test]
fn logs_and_evidence_need_a_run_dir() {
    let mut session = Session::with_builtins();
    for name in ["logs", "evidence", "metrics"] {
        let audience = if name == "metrics" {
            Audience::Dev
        } else {
            Audience::User
        };
        session.submit(audience, name, Value::Null).unwrap();
        let outcomes = session.drain_commands();
        assert!(matches!(outcomes[0].result, Err(CommandError::Handler(_))));
    }
}

struct SnapshotRuntime {
    metrics: Option<MetricsBundle>,
    checker: Option<CheckerBundle>,
    now: u64,
}

impl SessionRuntime for SnapshotRuntime {
    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, String> {
        self.now += budget_ns;
        Ok(budget_ns)
    }

    fn now_ns(&self) -> u64 {
        self.now
    }

    fn reset_requested(&mut self) -> bool {
        false
    }

    fn metrics_snapshot(&self) -> Option<MetricsBundle> {
        self.metrics.clone()
    }

    fn checker_snapshot(&self) -> Option<CheckerBundle> {
        self.checker.clone()
    }
}

fn metric_unit(
    id: &str,
    value: u64,
    canonical: bool,
) -> rhetsim_control::metrics::MetricUnitRecord {
    rhetsim_control::metrics::MetricUnitRecord {
        id: id.to_string(),
        kind: "rhetsim-test".to_string(),
        domain: "root".to_string(),
        model: Some("functional".to_string()),
        fidelity: Some("functional".to_string()),
        deterministic: canonical,
        descriptors: vec![rhetsim_control::metrics::MetricDescriptorRecord {
            name: "jobs".to_string(),
            unit: "count",
            kind: "counter",
            invariant: true,
            description: "completed jobs".to_string(),
        }],
        samples: vec![rhetsim_control::metrics::MetricSampleRecord {
            name: "jobs".to_string(),
            value,
            canonical,
        }],
    }
}

fn violation(rule: &'static str) -> rhetsim_core::checker::Violation {
    rhetsim_core::checker::Violation {
        rule,
        addr: 0x3000,
        size: rhetsim_core::mem::MemAccessSize::U32,
        kind: rhetsim_core::mem::MemAccessKind::Read,
        initiator: 1,
        detail: "unmapped access".to_string(),
    }
}

fn finalized_evidence(
    temp: &TempPath,
    runtime: SnapshotRuntime,
    checker_mode: Option<&str>,
) -> (RunDir, Value, Session) {
    let mut session = Session::with_builtins();
    session.set_label("observable manifest");
    let mut metadata = test_metadata();
    metadata.checker_mode = checker_mode.map(str::to_string);
    session.set_evidence_metadata(metadata);
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(runtime));
    session.run();
    session.tick(10).unwrap();
    session.shutdown();
    session.finalize_evidence().unwrap();
    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap()).unwrap();
    (run_dir, evidence, session)
}

#[test]
fn evidence_bundle_writes_metrics_and_checker_artifacts() {
    let temp = TempPath::new("metrics-checker");
    let metrics = MetricsBundle::from_units(vec![metric_unit("npu0", 4, true)]);
    let checker = CheckerBundle::from_violations(
        rhetsim_core::checker::CheckerMode::Warn,
        vec![violation("misaligned")],
    );
    let (run_dir, evidence, _session) = finalized_evidence(
        &temp,
        SnapshotRuntime {
            metrics: Some(metrics.clone()),
            checker: Some(checker),
            now: 0,
        },
        Some("warn"),
    );

    let metrics_text = std::fs::read_to_string(run_dir.metrics_path()).unwrap();
    let metrics_value: Value = serde_json::from_str(&metrics_text).unwrap();
    assert_eq!(metrics_value["units"][0]["id"], json!("npu0"));
    assert_eq!(metrics_value["units"][0]["samples"][0]["value"], json!(4));
    assert_eq!(metrics_value["digest"], json!(metrics.canonical_digest()));
    let checker_value: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.checker_path()).unwrap()).unwrap();
    assert_eq!(checker_value["mode"], json!("warn"));
    assert_eq!(checker_value["status"], json!("passed"));
    assert_eq!(checker_value["summary"]["total"], json!(1));

    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["session"]["exit_status"], json!("ok"));
    assert_eq!(evidence["metrics"]["path"], json!("metrics.json"));
    assert_eq!(
        evidence["metrics"]["digest"],
        json!(metrics.canonical_digest())
    );
    assert_eq!(evidence["metrics"]["units"], json!(1));
    assert_eq!(evidence["metrics"]["canonical_samples"], json!(1));
    assert_eq!(evidence["checker"]["mode"], json!("warn"));
    assert_eq!(evidence["checker"]["status"], json!("passed"));
    assert_eq!(evidence["checker"]["violations"], json!(1));

    let artifacts = evidence["artifacts"].as_array().unwrap();
    for (path, file) in [
        ("metrics.json", run_dir.metrics_path()),
        ("checker.json", run_dir.checker_path()),
        ("report.md", run_dir.report_path()),
    ] {
        let artifact = artifacts
            .iter()
            .find(|artifact| artifact["path"] == path)
            .unwrap_or_else(|| panic!("missing artifact {path}"));
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(artifact["bytes"], json!(bytes.len() as u64));
        assert_eq!(
            artifact["sha256"],
            json!(rhetsim_core::digest::sha256_prefixed(&bytes))
        );
    }
    let report = std::fs::read_to_string(run_dir.report_path()).unwrap();
    assert!(report.contains("metrics: 1 unit(s)"), "{report}");
    assert!(
        report.contains("checker: mode warn status **passed** violations 1"),
        "{report}"
    );
    assert!(report.contains("`metrics.json`"), "{report}");
    assert!(report.contains("`checker.json`"), "{report}");
    let digest = evidence["digest"].as_str().unwrap();
    let mut body = evidence.clone();
    let object = body.as_object_mut().unwrap();
    object.remove("digest");
    object.remove("digest_alg");
    object.remove("observed");
    assert_eq!(digest, rhetsim_control::evidence::canonical_sha256(&body));
}

#[test]
fn fail_checker_violation_fails_the_evidence_gate() {
    let temp = TempPath::new("checker-fail");
    let checker = CheckerBundle::from_violations(
        rhetsim_core::checker::CheckerMode::Fail,
        vec![violation("unmapped")],
    );
    let (run_dir, evidence, session) = finalized_evidence(
        &temp,
        SnapshotRuntime {
            metrics: Some(MetricsBundle::empty()),
            checker: Some(checker),
            now: 0,
        },
        Some("fail"),
    );
    assert!(session.checker_failed());
    assert!(session
        .checker_failure_message()
        .unwrap()
        .contains("checker failed"));
    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["session"]["exit_code"], json!(1));
    assert_eq!(evidence["session"]["exit_status"], json!("failed"));
    assert_eq!(evidence["checker"]["mode"], json!("fail"));
    assert_eq!(evidence["checker"]["status"], json!("failed"));
    assert_eq!(evidence["checker"]["passed"], json!(false));
    let checker_value: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.checker_path()).unwrap()).unwrap();
    assert_eq!(checker_value["status"], json!("failed"));
    assert_eq!(checker_value["violations"][0]["rule"], json!("unmapped"));
}

#[test]
fn metrics_command_is_dev_only_and_caches_snapshot() {
    let temp = TempPath::new("metrics-command");
    let metrics = MetricsBundle::from_units(vec![metric_unit("npu0", 7, true)]);
    let mut session = Session::with_builtins();
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(SnapshotRuntime {
        metrics: Some(metrics.clone()),
        checker: None,
        now: 0,
    }));
    session.run();
    assert!(matches!(
        session.submit(Audience::User, "metrics", Value::Null),
        Err(CommandError::AudienceDenied {
            required: Audience::Dev
        })
    ));
    session.submit(Audience::User, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let names: Vec<String> = outcomes[0].result.as_ref().unwrap()["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    assert!(!names.contains(&"metrics".to_string()));
    session.submit(Audience::Dev, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let names: Vec<String> = outcomes[0].result.as_ref().unwrap()["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&"metrics".to_string()));
    session
        .submit(Audience::Dev, "metrics", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(outcomes[0].result.as_ref().unwrap(), metrics.document());
    assert!(run_dir.metrics_path().is_file());
    session.shutdown();
    session
        .submit(Audience::Dev, "metrics", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(outcomes[0].result.as_ref().unwrap(), metrics.document());
}

#[test]
fn observed_metric_values_do_not_change_evidence_digest() {
    let temp_a = TempPath::new("observed-a");
    let temp_b = TempPath::new("observed-b");
    let bundle_a = MetricsBundle::from_units(vec![
        metric_unit("npu0", 2, true),
        metric_unit("host0", 10, false),
    ]);
    let bundle_b = MetricsBundle::from_units(vec![
        metric_unit("npu0", 2, true),
        metric_unit("host0", 999, false),
    ]);
    let (run_dir_a, evidence_a, _) = finalized_evidence(
        &temp_a,
        SnapshotRuntime {
            metrics: Some(bundle_a.clone()),
            checker: Some(CheckerBundle::off()),
            now: 0,
        },
        Some("off"),
    );
    let (_run_dir_b, evidence_b, _) = finalized_evidence(
        &temp_b,
        SnapshotRuntime {
            metrics: Some(bundle_b),
            checker: Some(CheckerBundle::off()),
            now: 0,
        },
        Some("off"),
    );
    assert_eq!(evidence_a["digest"], evidence_b["digest"]);
    let metrics_artifact = evidence_a["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == "metrics.json")
        .unwrap();
    assert_eq!(
        metrics_artifact["sha256"],
        json!(bundle_a.canonical_digest())
    );
    let raw = std::fs::read(run_dir_a.metrics_path()).unwrap();
    let observed_artifact = evidence_a["observed"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == "metrics.json")
        .unwrap();
    assert_eq!(observed_artifact["bytes"], json!(raw.len() as u64));
    assert_eq!(
        observed_artifact["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(&raw))
    );
}

fn read_timeline(run_dir: &RunDir) -> (Value, Vec<Value>) {
    let text = std::fs::read_to_string(run_dir.timeline_path()).expect("read timeline");
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().expect("header")).unwrap();
    let events = lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("timeline event"))
        .collect();
    (header, events)
}

#[test]
fn timeline_bundle_records_lifecycle_and_control_correlation() {
    let temp = TempPath::new("timeline-bundle");
    let mut session = Session::with_builtins();
    session.set_label("timeline manifest");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(SnapshotRuntime {
        metrics: Some(MetricsBundle::empty()),
        checker: Some(CheckerBundle::off()),
        now: 0,
    }));
    session.run();
    session.tick(10).unwrap();
    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.tick(10).unwrap();
    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.tick(10).unwrap();
    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    assert!(session.evidence_complete());

    let (header, events) = read_timeline(&run_dir);
    assert_eq!(header["schema_version"], json!(1));
    assert_eq!(header["seed"], json!(9));
    let digest = header["canonical_digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"));
    let mut previous = (0u64, 0u64);
    for event in &events {
        let step = event["step"].as_u64().unwrap();
        let seq = event["seq"].as_u64().unwrap();
        assert!((step, seq) >= previous, "timeline not sorted: {events:?}");
        previous = (step, seq);
        assert!(event.get("domain").is_some());
        assert!(event.get("kind").is_some());
        assert!(event.get("correlation_id").is_some());
        assert!(event.get("parent_id").is_some());
    }

    let command = events
        .iter()
        .find(|event| {
            event["kind"] == json!("control.command")
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("name=stop"))
        })
        .expect("stop control.command event");
    assert_eq!(command["correlation_id"], json!("cmd-0"));
    let command_id = command["id"].as_u64().unwrap();
    let state = events
        .iter()
        .find(|event| {
            event["kind"] == json!("session.state")
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("state=stopped"))
        })
        .expect("stopped session.state event");
    assert_eq!(state["correlation_id"], json!("cmd-0"));
    assert_eq!(state["parent_id"], json!(command_id));
    let completed = events
        .iter()
        .find(|event| {
            event["kind"] == json!("control.completed") && event["correlation_id"] == json!("cmd-0")
        })
        .expect("stop control.completed event");
    assert_eq!(completed["parent_id"], json!(command_id));
    assert!(events.iter().any(|event| {
        event["kind"] == json!("checker.result") && event["correlation_id"] == json!("checker")
    }));
    assert!(events.iter().any(|event| {
        event["kind"] == json!("metrics.snapshot") && event["correlation_id"] == json!("metrics")
    }));

    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap()).unwrap();
    assert_eq!(evidence["timeline"]["path"], json!("timeline.jsonl"));
    assert_eq!(evidence["timeline"]["digest"], json!(digest));
    assert_eq!(evidence["timeline"]["events"], json!(events.len()));
    assert_eq!(evidence["timeline"]["canonical"], json!(events.len()));
    assert_eq!(evidence["timeline"]["observed"], json!(0));
    let timeline_file = std::fs::read(run_dir.timeline_path()).unwrap();
    let artifact = evidence["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == json!("timeline.jsonl"))
        .expect("timeline artifact");
    assert_eq!(artifact["bytes"], json!(timeline_file.len() as u64));
    assert_eq!(
        artifact["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(&timeline_file))
    );
    let report = std::fs::read_to_string(run_dir.report_path()).unwrap();
    assert!(
        report.contains(&format!("timeline: {} event(s)", events.len())),
        "{report}"
    );
}

#[test]
fn observed_timeline_events_are_excluded_from_evidence_digest() {
    let run = |temp: &TempPath, detail: &str| {
        let mut session = Session::with_builtins();
        session.set_label("timeline observed");
        session.set_evidence_metadata(test_metadata());
        let run_dir = RunDir::new(temp.path().join("session"));
        session.set_run_dir(run_dir.clone()).unwrap();
        session.attach_runtime(Box::new(SnapshotRuntime {
            metrics: Some(MetricsBundle::empty()),
            checker: Some(CheckerBundle::off()),
            now: 0,
        }));
        session.run();
        session.tick(10).unwrap();
        {
            let handle = session.timeline_handle();
            let mut timeline = handle.lock().unwrap();
            let time_ns = timeline.last_time_ns().saturating_add(1);
            timeline.record_observed(
                time_ns,
                rhetsim_core::time::ClockDomain::Host,
                "host.sample",
                detail,
            );
        }
        session.shutdown();
        session.finalize_evidence().unwrap();
        let evidence: Value =
            serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap())
                .unwrap();
        (run_dir, evidence)
    };
    let temp_a = TempPath::new("timeline-observed-a");
    let temp_b = TempPath::new("timeline-observed-b");
    let (run_dir_a, evidence_a) = run(&temp_a, "host=1");
    let (_run_dir_b, evidence_b) = run(&temp_b, "host=2");
    assert_eq!(evidence_a["digest"], evidence_b["digest"]);
    assert_eq!(
        evidence_a["timeline"]["digest"],
        evidence_b["timeline"]["digest"]
    );
    assert_eq!(evidence_a["timeline"]["observed"], json!(1));
    let raw_a = std::fs::read(run_dir_a.timeline_path()).unwrap();
    let raw_b = std::fs::read(temp_b.path().join("session/timeline.jsonl")).unwrap();
    assert_ne!(raw_a, raw_b);
    let artifact = evidence_a["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == json!("timeline.jsonl"))
        .unwrap();
    assert_eq!(artifact["sha256"], evidence_a["timeline"]["digest"]);
    let observed_artifact = evidence_a["observed"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == json!("timeline.jsonl"))
        .unwrap();
    assert_eq!(observed_artifact["bytes"], json!(raw_a.len() as u64));
    assert_eq!(
        observed_artifact["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(&raw_a))
    );
    let timeline_text = String::from_utf8(raw_a).unwrap();
    assert!(timeline_text.contains("\"observed\":true"));
    assert!(timeline_text.contains("\"domain\":\"host\""));
}

#[test]
fn timeline_command_is_dev_only_and_reports_events() {
    let mut session = Session::with_builtins();
    let handle = rhetsim_core::time::Timeline::handle(5);
    {
        let mut timeline = handle.lock().unwrap();
        timeline.set_step(2);
        timeline.record_correlated(
            10,
            rhetsim_core::time::ClockDomain::Sim,
            "control.command",
            "cmd-7",
            "name=status",
        );
        timeline.record_observed(
            15,
            rhetsim_core::time::ClockDomain::Host,
            "host.sample",
            "host=1",
        );
    }
    session.attach_timeline(handle.clone());
    session.run();
    assert!(matches!(
        session.submit(Audience::User, "timeline", Value::Null),
        Err(CommandError::AudienceDenied {
            required: Audience::Dev
        })
    ));
    session
        .submit(Audience::Dev, "timeline", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    let result = outcomes[0].result.as_ref().unwrap();
    assert_eq!(result["schema_version"], json!(1));
    assert_eq!(result["seed"], json!(5));
    assert_eq!(result["digest_alg"], json!("sha256"));
    assert!(result["digest"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(result["summary"]["observed"], json!(1));
    let events = result["events"].as_array().unwrap();
    assert_eq!(result["summary"]["events"], json!(events.len()));
    assert_eq!(
        result["summary"]["canonical"],
        json!(events
            .iter()
            .filter(|event| event["observed"] == json!(false))
            .count())
    );
    assert!(events.len() >= 3);
    assert!(events.iter().any(|event| {
        event["kind"] == json!("control.command")
            && event["correlation_id"] == json!("cmd-7")
            && event["step"] == json!(2)
    }));
    assert!(events
        .iter()
        .any(|event| { event["observed"] == json!(true) && event["domain"] == json!("host") }));
}
