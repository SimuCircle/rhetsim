//! Shared command and session fixtures for control session unit tests.

use super::*;

pub(crate) struct Mutate;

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

pub(crate) struct Query;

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

pub(crate) struct DevQuery;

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

pub(crate) fn session_with(commands: impl FnOnce(&mut CommandRegistry)) -> Session {
    let mut registry = CommandRegistry::new();
    commands(&mut registry);
    Session::new(registry)
}

pub(crate) struct MockRuntime {
    pub(crate) steps: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) now: u64,
    pub(crate) started: bool,
}

impl SessionRuntime for MockRuntime {
    fn start(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        self.started = false;
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, rhetsim_control::OrchestrationError> {
        if !self.started {
            return Err("runtime is not started".to_string().into());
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

pub(crate) struct TempPath(std::path::PathBuf);

impl TempPath {
    pub(crate) fn new(tag: &str) -> Self {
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

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn help_names(outcome: &CommandOutcome) -> Vec<String> {
    outcome.result.as_ref().unwrap()["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect()
}

pub(crate) fn test_metadata() -> EvidenceMetadata {
    let mut metadata = EvidenceMetadata {
        manifest_digest: Some(rhetsim_core::digest::sha256_prefixed(b"manifest")),
        overrides_digest: None,
        source: Some("manifest".to_string()),
        backend: Some("platform".to_string()),
        seed: 9,
        checker_mode: Some("warn".to_string()),
        run_time_ns: None,
        quantum_ns: None,
        max_reboots: 0,
        replayable: true,
        component_pins: std::collections::BTreeMap::new(),
        env: std::collections::BTreeMap::new(),
    };
    metadata
        .component_pins
        .insert("rhetsim".to_string(), "abc123".to_string());
    metadata
}

pub(crate) struct SnapshotRuntime {
    pub(crate) metrics: Option<MetricsBundle>,
    pub(crate) checker: Option<CheckerBundle>,
    pub(crate) now: u64,
}

impl SessionRuntime for SnapshotRuntime {
    fn start(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, rhetsim_control::OrchestrationError> {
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

pub(crate) fn metric_unit(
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

pub(crate) fn violation(rule: &'static str) -> rhetsim_core::checker::Violation {
    rhetsim_core::checker::Violation {
        rule,
        addr: 0x3000,
        size: rhetsim_core::mem::MemAccessSize::U32,
        kind: rhetsim_core::mem::MemAccessKind::Read,
        initiator: 1,
        detail: "unmapped access".to_string(),
    }
}

pub(crate) fn finalized_evidence(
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
    session.run().unwrap();
    session.tick(10).unwrap();
    session.shutdown().unwrap();
    session.finalize_evidence().unwrap();
    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap()).unwrap();
    (run_dir, evidence, session)
}

pub(crate) fn read_timeline(run_dir: &RunDir) -> (Value, Vec<Value>) {
    let text = std::fs::read_to_string(run_dir.timeline_path()).expect("read timeline");
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().expect("header")).unwrap();
    let events = lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("timeline event"))
        .collect();
    (header, events)
}

#[derive(Default)]
pub(crate) struct ScriptedState {
    pub(crate) steps: u64,
    pub(crate) grace_steps: u64,
    pub(crate) poweroff_requests: u64,
    pub(crate) finished: bool,
    pub(crate) stopped: u64,
}

pub(crate) struct ScriptedRuntime {
    pub(crate) state: std::sync::Arc<std::sync::Mutex<ScriptedState>>,
    pub(crate) start_error: Option<String>,
    pub(crate) stop_error: Option<String>,
    pub(crate) finish_error: Option<String>,
    pub(crate) poweroff_supported: bool,
    pub(crate) exit_after_grace_steps: Option<(u64, rhetsim_core::host::ExitRequest)>,
    pub(crate) pending_exit: Option<rhetsim_core::host::ExitRequest>,
    pub(crate) now: u64,
    in_grace: bool,
    grace_remaining: Option<(u64, rhetsim_core::host::ExitRequest)>,
}

impl ScriptedRuntime {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Arc::new(std::sync::Mutex::new(ScriptedState::default())),
            start_error: None,
            stop_error: None,
            finish_error: None,
            poweroff_supported: false,
            exit_after_grace_steps: None,
            pending_exit: None,
            now: 0,
            in_grace: false,
            grace_remaining: None,
        }
    }
}

impl SessionRuntime for ScriptedRuntime {
    fn start(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        if let Some(error) = &self.start_error {
            return Err(error.clone().into());
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        if let Some(error) = &self.stop_error {
            return Err(error.clone().into());
        }
        self.state.lock().unwrap().stopped += 1;
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, rhetsim_control::OrchestrationError> {
        {
            let mut state = self.state.lock().unwrap();
            state.steps += 1;
            if self.in_grace {
                state.grace_steps += 1;
            }
        }
        if let Some((remaining, request)) = self.grace_remaining.as_mut() {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                self.pending_exit = Some(*request);
                self.grace_remaining = None;
                self.in_grace = false;
            }
        }
        self.now += budget_ns;
        Ok(budget_ns)
    }

    fn now_ns(&self) -> u64 {
        self.now
    }

    fn reset_requested(&mut self) -> bool {
        false
    }

    fn finish(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        if let Some(error) = &self.finish_error {
            return Err(error.clone().into());
        }
        self.state.lock().unwrap().finished = true;
        Ok(())
    }

    fn take_exit_request(&mut self) -> Option<rhetsim_core::host::ExitRequest> {
        self.pending_exit
    }

    fn request_guest_poweroff(&mut self) -> Result<bool, rhetsim_control::OrchestrationError> {
        self.state.lock().unwrap().poweroff_requests += 1;
        if !self.poweroff_supported {
            return Ok(false);
        }
        self.grace_remaining = self.exit_after_grace_steps;
        self.in_grace = true;
        Ok(true)
    }
}

pub(crate) struct EchoArgs;

impl TypedCommand for EchoArgs {
    type Args = Value;
    type Output = Value;

    fn name(&self) -> &'static str {
        "echo"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, _session: &mut Session, args: Self::Args) -> Result<Self::Output, CommandError> {
        Ok(args)
    }
}
