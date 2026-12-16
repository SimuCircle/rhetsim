//! Session state, command queue and events.
//!
//! Commands queue and are admitted at a step boundary. A [`SessionRuntime`]
//! may be attached; each [`Session::tick`] then applies pending commands and
//! advances the runtime by one budget while the session is running.

use crate::checker::CheckerBundle;
use crate::command::{
    Audience, CommandClass, CommandEntry, CommandError, CommandRegistry, RequestId, TypedCommand,
};
use crate::evidence::{
    EvidenceCommand as EvidenceCommandRecord, EvidenceInput, EvidenceMetadata, TimelineEvidence,
};
use crate::metrics::MetricsBundle;
use crate::run_dir::RunDir;
use rhetsim_core::time::{ClockDomain, EventId, Timeline, TimelineHandle};
use rhetsim_hotplug::{HotplugSnapshot, SlotCompletion, SlotRequest, SlotSubmit};
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

/// Most recent commands retained for evidence.
const RECENT_COMMANDS: usize = 64;

/// Session lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// Created, not running yet.
    Created,
    /// Running.
    Running,
    /// Frozen at a step boundary.
    Stopped,
    /// Shutdown in progress.
    ShuttingDown,
    /// Destroyed; only queries remain.
    Destroyed,
}

fn state_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Created => "created",
        SessionState::Running => "running",
        SessionState::Stopped => "stopped",
        SessionState::ShuttingDown => "shutting_down",
        SessionState::Destroyed => "destroyed",
    }
}

struct PendingCommand {
    id: RequestId,
    name: &'static str,
    args: Value,
    channel: Audience,
}

/// Result of applying one queued command.
pub struct CommandOutcome {
    /// Request id.
    pub request_id: RequestId,
    /// Command name.
    pub name: &'static str,
    /// Typed result as JSON.
    pub result: Result<Value, CommandError>,
}

/// One control-plane event.
#[derive(Clone, Debug)]
pub struct SessionEvent {
    /// Monotonic event sequence.
    pub seq: u64,
    /// Step at which the event was produced.
    pub step: u64,
    /// Audience allowed to see the event.
    pub audience: Audience,
    /// Related request id.
    pub request_id: Option<RequestId>,
    /// Event kind.
    pub kind: &'static str,
    /// Optional human/machine-readable detail.
    pub detail: Option<String>,
}

/// Realized domain reported by a runtime.
#[derive(Clone, Debug, Serialize)]
pub struct DomainSummary {
    /// Domain path.
    pub path: String,
    /// Units directly owned by the domain.
    pub units: usize,
}

/// Execution scope reported by a runtime.
#[derive(Clone, Debug, Serialize)]
pub struct ScopeSummary {
    /// Scope id.
    pub id: u32,
    /// Execution mode.
    pub mode: String,
    /// Units in the scope.
    pub units: usize,
    /// Executable units in the scope.
    pub exec_units: usize,
}

/// Snapshot of the attached runtime for `list`/`status`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct RuntimeSummary {
    /// Realized domains.
    pub domains: Vec<DomainSummary>,
    /// Total units across domains.
    pub units: usize,
    /// Executable units.
    pub executable_units: usize,
    /// Execution scopes.
    pub scopes: Vec<ScopeSummary>,
    /// Boundary count.
    pub boundaries: usize,
}

/// Runtime attached to a Session.
///
/// The real implementation wraps the realized platform and scheduler; tests
/// use a mock. The entry crate creates and attaches it.
pub trait SessionRuntime {
    /// Start/resume execution scopes.
    fn start(&mut self) -> Result<(), String>;
    /// Stop/pause execution scopes.
    fn stop(&mut self) -> Result<(), String>;
    /// Execute one budget and return the elapsed simulated time.
    fn step(&mut self, budget_ns: u64) -> Result<u64, String>;
    /// Current simulated time.
    fn now_ns(&self) -> u64;
    /// Whether a guest reset was requested.
    fn reset_requested(&mut self) -> bool;
    /// Describe the realized platform for control queries.
    fn summary(&self) -> Option<RuntimeSummary> {
        None
    }
    /// Snapshot per-component metrics for evidence/control queries.
    fn metrics_snapshot(&self) -> Option<MetricsBundle> {
        None
    }
    /// Snapshot checker mode, violations and summary for evidence.
    fn checker_snapshot(&self) -> Option<CheckerBundle> {
        None
    }
    /// Submit one mutating hotplug request.
    fn hotplug_submit(&mut self, _request: SlotRequest) -> Result<SlotSubmit, String> {
        Err("hotplug is not available in this session".to_string())
    }
    /// Advance pending hotplug operations by one platform step.
    fn hotplug_step(&mut self) -> Vec<SlotCompletion> {
        Vec::new()
    }
    /// Snapshot declared slots.
    fn hotplug_snapshot(&self) -> Option<HotplugSnapshot> {
        None
    }
}

#[derive(Clone, Default)]
struct SlotEvidenceState {
    initial: Vec<rhetsim_hotplug::SlotSnapshot>,
    current: Vec<rhetsim_hotplug::SlotSnapshot>,
    history: Vec<SlotCompletion>,
}

struct AppliedCommand {
    request_id: RequestId,
    name: &'static str,
    ok: bool,
}

#[derive(Clone)]
struct ActiveCorrelation {
    id: String,
    parent: Option<EventId>,
}

/// Session owning the command queue and lifecycle state.
pub struct Session {
    state: SessionState,
    step: u64,
    next_request_id: u64,
    registry: Arc<CommandRegistry>,
    queue: VecDeque<PendingCommand>,
    events: Vec<SessionEvent>,
    event_seq: u64,
    runtime: Option<Box<dyn SessionRuntime>>,
    label: String,
    run_dir: Option<RunDir>,
    channel: Audience,
    command_count: u64,
    command_log: VecDeque<AppliedCommand>,
    metadata: EvidenceMetadata,
    started_at_unix_ns: u64,
    exit_code: i32,
    evidence_written: bool,
    evidence_complete: bool,
    evidence_error: Option<String>,
    last_sim_ns: Option<u64>,
    console_available: bool,
    metrics: Option<MetricsBundle>,
    checker: Option<CheckerBundle>,
    timeline: TimelineHandle,
    active_correlation: Option<ActiveCorrelation>,
    timeline_checker_recorded: bool,
    timeline_metrics_recorded: bool,
    timeline_explicit: bool,
    pub(crate) ip: Option<rhetsim_ip::IpSession>,
    active_request: Option<RequestId>,
    slot_evidence: Option<SlotEvidenceState>,
}

fn now_unix_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl Session {
    /// Create a session with `registry`.
    pub fn new(registry: CommandRegistry) -> Self {
        Self {
            state: SessionState::Created,
            step: 0,
            next_request_id: 0,
            registry: Arc::new(registry),
            queue: VecDeque::new(),
            events: Vec::new(),
            event_seq: 0,
            runtime: None,
            label: "session".to_string(),
            run_dir: None,
            channel: Audience::User,
            command_count: 0,
            command_log: VecDeque::new(),
            metadata: EvidenceMetadata::default(),
            started_at_unix_ns: now_unix_ns(),
            exit_code: 0,
            evidence_written: false,
            evidence_complete: false,
            evidence_error: None,
            last_sim_ns: None,
            console_available: false,
            metrics: None,
            checker: None,
            timeline: Timeline::handle(0),
            active_correlation: None,
            timeline_checker_recorded: false,
            timeline_metrics_recorded: false,
            timeline_explicit: false,
            ip: None,
            active_request: None,
            slot_evidence: None,
        }
    }

    /// Share a timeline handle with the runtime and evidence bundle.
    pub fn attach_timeline(&mut self, timeline: TimelineHandle) {
        self.timeline = timeline;
        self.timeline_explicit = true;
    }

    /// The session's timeline handle.
    pub fn timeline_handle(&self) -> TimelineHandle {
        Arc::clone(&self.timeline)
    }

    /// Attach a realized runtime and capture the initial slot topology.
    pub fn attach_runtime(&mut self, runtime: Box<dyn SessionRuntime>) {
        if let Some(snapshot) = runtime.hotplug_snapshot() {
            self.slot_evidence = Some(SlotEvidenceState {
                initial: snapshot.slots.clone(),
                current: snapshot.slots,
                history: Vec::new(),
            });
        } else {
            self.slot_evidence = None;
        }
        self.runtime = Some(runtime);
    }

    /// Record whether the frontend found a guest console for `console`.
    pub fn set_console_available(&mut self, available: bool) {
        self.console_available = available;
    }

    /// Current simulated time, if a runtime is attached.
    pub fn now_ns(&self) -> Option<u64> {
        self.runtime.as_ref().map(|runtime| runtime.now_ns())
    }

    /// Whether the guest requested a reset.
    pub fn reset_requested(&mut self) -> bool {
        self.runtime
            .as_mut()
            .is_some_and(|runtime| runtime.reset_requested())
    }

    /// Latest simulated time observed, including before shutdown dropped the
    /// runtime.
    pub fn last_sim_ns(&self) -> Option<u64> {
        self.last_sim_ns
    }

    /// Set the manifest/session label used by run-dir evidence.
    pub fn set_label(&mut self, label: impl Into<String>) {
        self.label = label.into();
    }

    /// Session label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Set the evidence metadata (manifest digest, source, backend, seed,
    /// checker mode, replayability, pins and env).
    pub fn set_evidence_metadata(&mut self, metadata: EvidenceMetadata) {
        if !self.timeline_explicit {
            if let Ok(mut timeline) = self.timeline.lock() {
                timeline.set_seed(metadata.seed);
            }
        }
        self.metadata = metadata;
    }

    /// Borrow the evidence metadata for incremental frontend updates.
    pub fn evidence_metadata_mut(&mut self) -> &mut EvidenceMetadata {
        &mut self.metadata
    }

    /// Record the process/run exit code written into evidence.
    pub fn set_exit_code(&mut self, code: i32) {
        self.exit_code = code;
    }

    /// Attach and create the session's run directory.
    pub fn set_run_dir(&mut self, run_dir: RunDir) -> std::io::Result<()> {
        run_dir.ensure()?;
        self.run_dir = Some(run_dir);
        self.started_at_unix_ns = now_unix_ns();
        self.evidence_written = false;
        self.evidence_complete = false;
        self.evidence_error = None;
        self.timeline_checker_recorded = false;
        self.timeline_metrics_recorded = false;
        Ok(())
    }

    /// Attached run directory.
    pub fn run_dir(&self) -> Option<&RunDir> {
        self.run_dir.as_ref()
    }

    /// Final evidence path, if a run directory is attached.
    pub fn evidence_path(&self) -> Option<PathBuf> {
        self.run_dir.as_ref().map(RunDir::evidence_path)
    }

    /// Whether any evidence document has been written in this session.
    pub fn evidence_written(&self) -> bool {
        self.evidence_written
    }

    /// Whether the written evidence document is complete.
    pub fn evidence_complete(&self) -> bool {
        self.evidence_complete
    }

    /// Latest metrics snapshot captured from the runtime.
    pub fn metrics_bundle(&self) -> Option<&MetricsBundle> {
        self.metrics.as_ref()
    }

    /// Latest checker snapshot captured from the runtime.
    pub fn checker_bundle(&self) -> Option<&CheckerBundle> {
        self.checker.as_ref()
    }

    /// Whether the checker gate failed (`Fail` mode with violations).
    pub fn checker_failed(&self) -> bool {
        self.checker.as_ref().is_some_and(CheckerBundle::failed)
    }

    /// Human-readable checker failure description, when the gate failed.
    pub fn checker_failure_message(&self) -> Option<String> {
        let checker = self.checker.as_ref()?;
        if !checker.failed() {
            return None;
        }
        Some(format!(
            "checker failed: {} violation(s) in {} mode",
            checker.total(),
            checker.mode_name()
        ))
    }

    fn capture_runtime_state(&mut self) {
        let metrics = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.metrics_snapshot());
        let checker = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.checker_snapshot());
        if let Some(metrics) = metrics {
            self.metrics = Some(metrics);
        }
        if let Some(checker) = checker {
            self.checker = Some(checker);
        }
    }

    /// Record a canonical timeline event at the current step/simulated time.
    pub fn record_event(&mut self, kind: &str, detail: impl Into<String>) -> Option<EventId> {
        self.record_with_active(kind, detail.into())
    }

    /// Record a canonical timeline event with an explicit correlation id.
    pub fn record_event_correlated(
        &mut self,
        kind: &str,
        correlation_id: &str,
        detail: impl Into<String>,
    ) -> Option<EventId> {
        self.record_timeline_event_inner(kind, Some(correlation_id), None, detail.into())
    }

    fn record_timeline_event_inner(
        &self,
        kind: &str,
        correlation_id: Option<&str>,
        cause: Option<EventId>,
        detail: String,
    ) -> Option<EventId> {
        let time_ns = self.now_ns().or(self.last_sim_ns).unwrap_or(0);
        let step = self.step;
        let mut timeline = self.timeline.lock().ok()?;
        timeline.set_step(step);
        match (cause, correlation_id) {
            (Some(cause), Some(correlation_id)) => timeline
                .record_caused_correlated(
                    cause,
                    time_ns,
                    ClockDomain::Sim,
                    kind,
                    correlation_id,
                    detail,
                )
                .ok(),
            (Some(cause), None) => timeline
                .record_caused(cause, time_ns, ClockDomain::Sim, kind, detail)
                .ok(),
            (None, Some(correlation_id)) => Some(timeline.record_correlated(
                time_ns,
                ClockDomain::Sim,
                kind,
                correlation_id,
                detail,
            )),
            (None, None) => Some(timeline.record(time_ns, ClockDomain::Sim, kind, detail)),
        }
    }

    fn record_with_active(&mut self, kind: &str, detail: String) -> Option<EventId> {
        let active = self.active_correlation.clone();
        match active {
            Some(active) => {
                self.record_timeline_event_inner(kind, Some(&active.id), active.parent, detail)
            }
            None => self.record_timeline_event_inner(kind, None, None, detail),
        }
    }

    fn record_observability_timeline(&mut self) {
        if !self.timeline_checker_recorded {
            if let Some(checker) = self.checker.clone() {
                self.record_event_correlated(
                    "checker.result",
                    "checker",
                    format!(
                        "mode={} status={} violations={}",
                        checker.mode_name(),
                        checker.status(),
                        checker.total()
                    ),
                );
                for (rule, count) in checker.summary().by_rule.iter() {
                    self.record_event_correlated(
                        "checker.rule",
                        "checker",
                        format!("rule={rule} count={count}"),
                    );
                }
                self.timeline_checker_recorded = true;
            }
        }
        if !self.timeline_metrics_recorded {
            if let Some(metrics) = self.metrics.clone() {
                self.record_event_correlated(
                    "metrics.snapshot",
                    "metrics",
                    format!(
                        "digest={} units={} canonical_samples={} observed_samples={}",
                        metrics.canonical_digest(),
                        metrics.unit_count(),
                        metrics.canonical_sample_count(),
                        metrics.observed_sample_count()
                    ),
                );
                self.timeline_metrics_recorded = true;
            }
        }
    }

    fn write_timeline_bundle(&self, run_dir: &RunDir) -> Result<TimelineEvidence, String> {
        let (text, summary, digest) = {
            let timeline = self
                .timeline
                .lock()
                .map_err(|_| "timeline lock poisoned".to_string())?;
            (
                timeline.to_jsonl(),
                timeline.summary(),
                timeline.canonical_sha256(),
            )
        };
        run_dir
            .write_timeline(&text)
            .map_err(|error| format!("write timeline: {error}"))?;
        Ok(TimelineEvidence {
            events: summary.events,
            canonical: summary.canonical,
            observed: summary.observed,
            digest,
        })
    }

    /// Finalize a complete evidence bundle once. Returns `None` without a run
    /// directory.
    pub fn finalize_evidence(&mut self) -> Result<Option<PathBuf>, String> {
        if self.evidence_complete {
            return Ok(self.evidence_path());
        }
        self.write_evidence(true)
    }

    /// Write a partial/aborted evidence bundle (`complete=false`). A later
    /// complete finalize overwrites it.
    pub fn finalize_partial_evidence(&mut self) -> Result<Option<PathBuf>, String> {
        if self.evidence_complete {
            return Ok(self.evidence_path());
        }
        self.write_evidence(false)
    }

    fn write_evidence(&mut self, complete: bool) -> Result<Option<PathBuf>, String> {
        let Some(run_dir) = self.run_dir.clone() else {
            return Ok(None);
        };
        self.capture_runtime_state();
        if self.checker_failed() {
            self.exit_code = if self.exit_code == 0 {
                1
            } else {
                self.exit_code
            };
        }
        self.record_observability_timeline();
        if let Some(metrics) = &self.metrics {
            if let Err(error) = run_dir.write_metrics(&metrics.to_json_pretty()) {
                let message = format!("write metrics: {error}");
                self.evidence_error = Some(message.clone());
                return Err(message);
            }
        }
        if let Some(checker) = &self.checker {
            if let Err(error) = run_dir.write_checker(&checker.to_json_pretty()) {
                let message = format!("write checker: {error}");
                self.evidence_error = Some(message.clone());
                return Err(message);
            }
        }
        let timeline = match self.write_timeline_bundle(&run_dir) {
            Ok(timeline) => timeline,
            Err(message) => {
                self.evidence_error = Some(message.clone());
                return Err(message);
            }
        };
        let commands = self
            .command_log
            .iter()
            .map(|command| EvidenceCommandRecord {
                request_id: command.request_id.0,
                name: command.name,
                ok: command.ok,
            })
            .collect();
        let ended_at_unix_ns = now_unix_ns();
        let ips = self.ip.as_ref().and_then(rhetsim_ip::IpSession::evidence);
        let slots = self.slot_evidence_value();
        let input = EvidenceInput {
            label: &self.label,
            metadata: &self.metadata,
            state: state_name(self.state),
            steps: self.step,
            simulated_ns: self.last_sim_ns,
            command_count: self.command_count,
            event_count: self.event_seq,
            commands,
            complete,
            exit_code: self.exit_code,
            started_at_unix_ns: self.started_at_unix_ns,
            ended_at_unix_ns,
            metrics: self.metrics.as_ref(),
            checker: self.checker.as_ref(),
            timeline: Some(&timeline),
            ips,
            slots,
        };
        match run_dir.write_evidence_bundle(&input) {
            Ok(path) => {
                self.evidence_written = true;
                self.evidence_complete = complete;
                self.evidence_error = None;
                self.push_event(
                    "session.evidence",
                    Audience::User,
                    None,
                    Some(path.display().to_string()),
                );
                Ok(Some(path))
            }
            Err(error) => {
                let message = format!("write evidence: {error}");
                self.evidence_error = Some(message.clone());
                Err(message)
            }
        }
    }

    /// Take the last evidence write error, if any.
    pub fn take_evidence_error(&mut self) -> Option<String> {
        self.evidence_error.take()
    }

    /// Audience of the command currently being applied.
    pub fn channel(&self) -> Audience {
        self.channel
    }

    fn builtin_registry() -> CommandRegistry {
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
        crate::slot_commands::register(&mut registry)
            .expect("built-in slot commands must register");
        registry
    }

    /// Create a session with the built-in lifecycle/query commands.
    pub fn with_builtins() -> Self {
        Self::new(Self::builtin_registry())
    }

    /// Create a session with the built-in commands plus developer `ip`
    /// commands backed by `ip`.
    pub fn with_builtins_and_ip(ip: rhetsim_ip::IpSession) -> Self {
        let mut registry = Self::builtin_registry();
        crate::ip_commands::register(&mut registry).expect("built-in ip commands must register");
        let mut session = Self::new(registry);
        session.ip = Some(ip);
        session
    }

    /// Emit a control-plane session event associated with the active command.
    pub fn emit_event(&mut self, kind: &'static str, audience: Audience, detail: Option<String>) {
        let request_id = self.active_request;
        self.push_event(kind, audience, request_id, detail);
    }

    pub(crate) fn active_request_id(&self) -> u64 {
        self.active_request.map(|id| id.0).unwrap_or(0)
    }

    pub(crate) fn hotplug_submit(&mut self, request: SlotRequest) -> Result<SlotSubmit, String> {
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| "no runtime attached".to_string())?;
        runtime.hotplug_submit(request)
    }

    pub(crate) fn hotplug_snapshot(&self) -> Option<HotplugSnapshot> {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.hotplug_snapshot())
    }

    fn drain_hotplug_completions(&mut self) {
        let completions = {
            let Some(runtime) = self.runtime.as_mut() else {
                return;
            };
            runtime.hotplug_step()
        };
        for completion in completions {
            let kind = completion.event_kind();
            let detail = format!(
                "request_id={} slot={} action={} forced={} presence={} power={} attention={} state={} detail={}",
                completion.request_id,
                completion.slot,
                completion.action,
                completion.forced,
                completion.state.presence.name(),
                completion.state.power.name(),
                completion.state.attention.name(),
                completion.state.state.name(),
                completion.detail
            );
            self.record_event_correlated(
                kind,
                &format!("cmd-{}", completion.request_id),
                detail.clone(),
            );
            self.push_event(
                kind,
                Audience::Dev,
                Some(RequestId(completion.request_id)),
                Some(detail),
            );
            if let Some(evidence) = self.slot_evidence.as_mut() {
                if let Some(slot) = evidence
                    .current
                    .iter_mut()
                    .find(|slot| slot.id == completion.slot)
                {
                    *slot = completion.state.clone();
                } else {
                    evidence.current.push(completion.state.clone());
                }
                evidence.history.push(completion);
            }
        }
    }

    fn slot_evidence_value(&self) -> Option<Value> {
        let evidence = self.slot_evidence.as_ref()?;
        if evidence.initial.is_empty() && evidence.current.is_empty() && evidence.history.is_empty()
        {
            return None;
        }
        Some(serde_json::json!({
            "initial": evidence.initial,
            "current": evidence.current,
            "history": evidence.history,
        }))
    }

    /// Current lifecycle state.
    pub fn state(&self) -> SessionState {
        self.state
    }

    /// Current step.
    pub fn step(&self) -> u64 {
        self.step
    }

    /// Number of queued commands.
    pub fn queued_commands(&self) -> usize {
        self.queue.len()
    }

    /// Registered commands.
    pub fn command_names(&self) -> Vec<&'static str> {
        self.registry.names()
    }

    /// Submit a command for the next step boundary.
    pub fn submit(
        &mut self,
        channel: Audience,
        name: &str,
        args: Value,
    ) -> Result<RequestId, CommandError> {
        let entry = self
            .registry
            .get(name)
            .ok_or_else(|| CommandError::UnknownCommand(name.to_string()))?;
        if !channel.allows(entry.audience()) {
            return Err(CommandError::AudienceDenied {
                required: entry.audience(),
            });
        }
        let id = RequestId(self.next_request_id);
        self.next_request_id += 1;
        self.queue.push_back(PendingCommand {
            id,
            name: entry.name(),
            args,
            channel,
        });
        Ok(id)
    }

    fn set_timeline_step(&self) {
        if let Ok(mut timeline) = self.timeline.lock() {
            timeline.set_step(self.step);
        }
    }

    /// Advance one step and apply all queued commands in order.
    pub fn advance_step(&mut self) -> Vec<CommandOutcome> {
        self.step += 1;
        self.set_timeline_step();
        let outcomes = self.drain_commands();
        self.drain_hotplug_completions();
        outcomes
    }

    /// One Session tick: apply queued commands at the step boundary, then run
    /// one runtime budget if the session is still running.
    pub fn tick(&mut self, budget_ns: u64) -> Result<Vec<CommandOutcome>, String> {
        self.step += 1;
        self.set_timeline_step();
        let outcomes = self.drain_commands();
        if self.state == SessionState::Running {
            if let Some(runtime) = &mut self.runtime {
                runtime.step(budget_ns)?;
                self.last_sim_ns = Some(runtime.now_ns());
            }
            self.drain_hotplug_completions();
        }
        Ok(outcomes)
    }

    /// Apply all queued commands in order, then finalize evidence once the
    /// session has been destroyed.
    pub fn drain_commands(&mut self) -> Vec<CommandOutcome> {
        let mut outcomes = Vec::new();
        while let Some(pending) = self.queue.pop_front() {
            outcomes.push(self.apply(pending));
        }
        if self.state == SessionState::Destroyed {
            if let Err(error) = self.finalize_evidence() {
                tracing::warn!(target: "control", "{error}");
            }
        }
        outcomes
    }

    /// Drain control events.
    pub fn take_events(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.events)
    }

    /// Borrow control events.
    pub fn events(&self) -> &[SessionEvent] {
        &self.events
    }

    /// Stop a running session (idempotent).
    pub fn stop(&mut self) {
        if self.state == SessionState::Running {
            if let Some(runtime) = &mut self.runtime {
                let _ = runtime.stop();
            }
            self.state = SessionState::Stopped;
            self.record_with_active("session.state", "state=stopped".to_string());
            self.push_event(
                "session.stopped",
                Audience::User,
                None,
                Some("state=stopped".to_string()),
            );
        }
    }

    /// Resume a created/stopped session.
    pub fn run(&mut self) {
        if matches!(self.state, SessionState::Created | SessionState::Stopped) {
            let kind = if self.state == SessionState::Created {
                "session.started"
            } else {
                "session.resumed"
            };
            if let Some(runtime) = &mut self.runtime {
                let _ = runtime.start();
            }
            self.state = SessionState::Running;
            self.record_with_active("session.state", "state=running".to_string());
            self.push_event(
                kind,
                Audience::User,
                None,
                Some("state=running".to_string()),
            );
        }
    }

    /// Shut the session down, capturing final metrics/checker snapshots.
    pub fn shutdown(&mut self) {
        if self.state != SessionState::Destroyed {
            self.last_sim_ns = self.now_ns().or(self.last_sim_ns);
            if let Some(runtime) = &mut self.runtime {
                let _ = runtime.stop();
            }
            self.capture_runtime_state();
            if self.checker_failed() && self.exit_code == 0 {
                self.exit_code = 1;
            }
            self.runtime = None;
            self.state = SessionState::ShuttingDown;
            self.state = SessionState::Destroyed;
            let exit_code = self.exit_code;
            self.record_with_active(
                "session.state",
                format!("state=destroyed exit_code={exit_code}"),
            );
            self.push_event(
                "session.destroyed",
                Audience::User,
                None,
                Some(format!("state=destroyed exit_code={exit_code}")),
            );
        }
    }

    fn apply(&mut self, pending: PendingCommand) -> CommandOutcome {
        let correlation_id = format!("cmd-{}", pending.id.0);
        let command_event = self.record_timeline_event_inner(
            "control.command",
            Some(&correlation_id),
            None,
            format!(
                "request_id={} name={} audience={}",
                pending.id.0,
                pending.name,
                audience_name(pending.channel)
            ),
        );
        self.active_correlation = Some(ActiveCorrelation {
            id: correlation_id.clone(),
            parent: command_event,
        });
        let result = self.execute_pending(&pending);
        self.active_correlation = None;
        let ok = result.is_ok();
        let detail = match &result {
            Ok(_) => format!("request_id={} name={} ok=true", pending.id.0, pending.name),
            Err(error) => format!(
                "request_id={} name={} ok=false error={error}",
                pending.id.0, pending.name
            ),
        };
        self.record_timeline_event_inner(
            if ok {
                "control.completed"
            } else {
                "control.failed"
            },
            Some(&correlation_id),
            command_event,
            detail,
        );
        self.command_count += 1;
        self.command_log.push_back(AppliedCommand {
            request_id: pending.id,
            name: pending.name,
            ok,
        });
        while self.command_log.len() > RECENT_COMMANDS {
            self.command_log.pop_front();
        }
        let kind = if ok {
            "command.completed"
        } else {
            "command.failed"
        };
        self.push_event(
            kind,
            pending.channel,
            Some(pending.id),
            Some(format!("name={} ok={ok}", pending.name)),
        );
        CommandOutcome {
            request_id: pending.id,
            name: pending.name,
            result,
        }
    }

    fn execute_pending(&mut self, pending: &PendingCommand) -> Result<Value, CommandError> {
        let entry = self
            .registry
            .get(pending.name)
            .ok_or_else(|| CommandError::UnknownCommand(pending.name.to_string()))?;
        if !pending.channel.allows(entry.audience()) {
            return Err(CommandError::AudienceDenied {
                required: entry.audience(),
            });
        }
        if matches!(
            self.state,
            SessionState::ShuttingDown | SessionState::Destroyed
        ) && entry.class() == CommandClass::Mutating
        {
            return Err(CommandError::Aborted { name: entry.name() });
        }
        self.admit(entry.as_ref())?;
        self.channel = pending.channel;
        self.active_request = Some(pending.id);
        let result = entry.execute(self, pending.args.clone());
        self.active_request = None;
        self.channel = Audience::User;
        result
    }

    fn admit(&self, entry: &dyn CommandEntry) -> Result<(), CommandError> {
        let class = entry.class();
        let name = entry.name();
        let allowed = match self.state {
            SessionState::Running => true,
            SessionState::Stopped => {
                !matches!(class, CommandClass::Mutating | CommandClass::Console)
            }
            SessionState::ShuttingDown => {
                matches!(class, CommandClass::Query | CommandClass::Library)
                    || (class == CommandClass::Lifecycle && matches!(name, "stop" | "shutdown"))
            }
            SessionState::Created | SessionState::Destroyed => {
                matches!(class, CommandClass::Query | CommandClass::Library)
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(CommandError::AdmissionDenied {
                state: self.state,
                class,
            })
        }
    }

    fn push_event(
        &mut self,
        kind: &'static str,
        audience: Audience,
        request_id: Option<RequestId>,
        detail: Option<String>,
    ) {
        self.event_seq += 1;
        self.events.push(SessionEvent {
            seq: self.event_seq,
            step: self.step,
            audience,
            request_id,
            kind,
            detail,
        });
    }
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
        session.stop();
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
        session.run();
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
        session.shutdown();
        Ok(state_name(session.state()).to_string())
    }
}

#[derive(Serialize)]
struct Status {
    state: &'static str,
    step: u64,
    queued: usize,
    now_ns: Option<u64>,
    label: String,
    run_dir: Option<String>,
}

struct StatusCommand;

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
            now_ns: session.now_ns().or(session.last_sim_ns()),
            label: session.label().to_string(),
            run_dir: session
                .run_dir()
                .map(|run_dir| run_dir.root().display().to_string()),
        })
    }
}

fn audience_name(audience: Audience) -> &'static str {
    match audience {
        Audience::User => "user",
        Audience::Dev => "dev",
    }
}

fn class_name(class: CommandClass) -> &'static str {
    match class {
        CommandClass::Query => "query",
        CommandClass::Lifecycle => "lifecycle",
        CommandClass::Mutating => "mutating",
        CommandClass::Library => "library",
        CommandClass::Console => "console",
    }
}

#[derive(Serialize)]
struct HelpEntry {
    name: &'static str,
    audience: &'static str,
    class: &'static str,
}

#[derive(Serialize)]
struct Help {
    commands: Vec<HelpEntry>,
}

struct HelpCommand;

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
        let timeline = session
            .timeline
            .lock()
            .map_err(|_| CommandError::Handler("timeline lock poisoned".to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{CommandError, TypedCommand};
    use serde_json::json;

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
        assert_eq!(digest, crate::evidence::canonical_sha256(&body));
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
        let evidence: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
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
        let evidence: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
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

    fn metric_unit(id: &str, value: u64, canonical: bool) -> crate::metrics::MetricUnitRecord {
        crate::metrics::MetricUnitRecord {
            id: id.to_string(),
            kind: "rhetsim-test".to_string(),
            domain: "root".to_string(),
            model: Some("functional".to_string()),
            fidelity: Some("functional".to_string()),
            deterministic: canonical,
            descriptors: vec![crate::metrics::MetricDescriptorRecord {
                name: "jobs".to_string(),
                unit: "count",
                kind: "counter",
                invariant: true,
                description: "completed jobs".to_string(),
            }],
            samples: vec![crate::metrics::MetricSampleRecord {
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
            serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap())
                .unwrap();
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
            serde_json::from_str(&std::fs::read_to_string(run_dir.checker_path()).unwrap())
                .unwrap();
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
        assert_eq!(digest, crate::evidence::canonical_sha256(&body));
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
            serde_json::from_str(&std::fs::read_to_string(run_dir.checker_path()).unwrap())
                .unwrap();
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
                event["kind"] == json!("control.completed")
                    && event["correlation_id"] == json!("cmd-0")
            })
            .expect("stop control.completed event");
        assert_eq!(completed["parent_id"], json!(command_id));
        assert!(events.iter().any(|event| {
            event["kind"] == json!("checker.result") && event["correlation_id"] == json!("checker")
        }));
        assert!(events.iter().any(|event| {
            event["kind"] == json!("metrics.snapshot")
                && event["correlation_id"] == json!("metrics")
        }));

        let evidence: Value =
            serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap())
                .unwrap();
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
}
