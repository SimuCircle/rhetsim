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
use rhetsim_core::error::{OrchestrationError, OrchestrationResult};
use rhetsim_core::host::{ExitKind, ExitRequest};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{ClockDomain, EventId, Timeline, TimelineHandle};
use rhetsim_hotplug::{HotplugSnapshot, SlotCompletion, SlotRequest, SlotSubmit};
use rhetsim_kit::SharedCatalog;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

pub mod commands;
mod events;
mod evidence;
mod lifecycle;
mod runtime;
mod timeline;
use commands::audience_name;
pub use runtime::{DomainSummary, RuntimeSummary, ScopeSummary, SessionRuntime};

/// Most recent commands retained for evidence.
const RECENT_COMMANDS: usize = 64;
/// Maximum pending commands admitted into the session queue.
pub const MAX_PENDING_COMMANDS: usize = 256;
/// Maximum retained session events before oldest events are dropped.
pub const MAX_SESSION_EVENTS: usize = 4096;
/// Deterministic shutdown grace budget in runtime step quanta.
pub const SHUTDOWN_TIMEOUT_STEPS: u64 = 100;
/// Default step budget used when shutdown runs before any session tick.
const DEFAULT_STEP_BUDGET_NS: u64 = 1_000_000;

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

#[derive(Clone, Default)]
struct SlotEvidenceState {
    initial: Vec<rhetsim_hotplug::SlotSnapshot>,
    current: Vec<rhetsim_hotplug::SlotSnapshot>,
    history: Vec<SlotCompletion>,
}

struct AppliedCommand {
    request_id: RequestId,
    name: &'static str,
    args: Value,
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
    event_buffer: events::SessionEventBuffer,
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
    last_budget_ns: u64,
    exit_seen: bool,
    auto_finalize_evidence: bool,
    console_available: bool,
    metrics: Option<MetricsBundle>,
    checker: Option<CheckerBundle>,
    boundaries: Option<Value>,
    timeline: TimelineHandle,
    active_correlation: Option<ActiveCorrelation>,
    timeline_checker_recorded: bool,
    timeline_metrics_recorded: bool,
    timeline_explicit: bool,
    pub(crate) ip: Option<rhetsim_ip::IpSession>,
    pub(crate) catalog: Option<SharedCatalog>,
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
            event_buffer: events::SessionEventBuffer::default(),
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
            last_budget_ns: DEFAULT_STEP_BUDGET_NS,
            exit_seen: false,
            auto_finalize_evidence: true,
            console_available: false,
            metrics: None,
            checker: None,
            boundaries: None,
            timeline: Timeline::handle(0),
            active_correlation: None,
            timeline_checker_recorded: false,
            timeline_metrics_recorded: false,
            timeline_explicit: false,
            ip: None,
            catalog: None,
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

    /// Attach the runtime's shared component catalog.
    pub fn attach_catalog(&mut self, catalog: SharedCatalog) {
        self.catalog = Some(catalog);
    }

    /// Real-time live unit kind counts from the attached runtime.
    pub(crate) fn live_unit_kinds(&self) -> BTreeMap<String, usize> {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.live_unit_kinds())
            .unwrap_or_default()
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
            {
                let mut timeline = self.timeline.lock_or_recover();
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

    /// Process exit code recorded in evidence.
    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }

    /// Enable or disable automatic evidence finalization from
    /// [`Self::drain_commands`] when a command destroys the session.
    ///
    /// Frontends that must run entry-owned boot finalization before writing
    /// evidence disable this and call [`Self::finalize_evidence`] themselves.
    pub fn set_auto_finalize_evidence(&mut self, enabled: bool) {
        self.auto_finalize_evidence = enabled;
    }

    /// Set metrics/checker snapshots collected outside the attached runtime.
    pub fn set_evidence_snapshots(
        &mut self,
        metrics: Option<MetricsBundle>,
        checker: Option<CheckerBundle>,
    ) {
        self.metrics = metrics;
        self.checker = checker;
    }

    /// Set the progress fields used by evidence for detached batch runs.
    pub fn set_evidence_progress(&mut self, steps: u64, simulated_ns: Option<u64>) {
        self.step = steps;
        self.last_sim_ns = simulated_ns;
    }

    /// Attach and prepare the session's run directory for a fresh run.
    pub fn set_run_dir(&mut self, run_dir: RunDir) -> std::io::Result<()> {
        run_dir.prepare()?;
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
        self.boundaries = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.boundary_evidence());
    }

    /// Audience of the command currently being applied.
    pub fn channel(&self) -> Audience {
        self.channel
    }

    /// Create a session with the built-in lifecycle/query commands.
    pub fn with_builtins() -> Self {
        Self::new(commands::builtin_registry())
    }

    /// Create a session with the built-in commands plus developer `ip`
    /// commands backed by `ip`.
    pub fn with_builtins_and_ip(ip: rhetsim_ip::IpSession) -> Self {
        let mut registry = commands::builtin_registry();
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

    pub(crate) fn hotplug_submit(
        &mut self,
        request: SlotRequest,
    ) -> OrchestrationResult<SlotSubmit> {
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| OrchestrationError::invalid_state("no runtime attached"))?;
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
            let detail = crate::execute::slot_completion_detail(&completion);
            let request_id = completion.request_id.map(RequestId);
            if let Some(id) = request_id {
                self.record_event_correlated(kind, &format!("cmd-{}", id.0), detail.clone());
            } else {
                self.record_event(kind, detail.clone());
            }
            self.push_event(kind, Audience::Dev, request_id, Some(detail));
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

    /// Install slot evidence captured by a batch execution path.
    pub fn set_slot_evidence(
        &mut self,
        initial: Vec<rhetsim_hotplug::SlotSnapshot>,
        current: Vec<rhetsim_hotplug::SlotSnapshot>,
        history: Vec<SlotCompletion>,
    ) {
        self.slot_evidence = Some(SlotEvidenceState {
            initial,
            current,
            history,
        });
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
        if self.queue.len() >= MAX_PENDING_COMMANDS {
            return Err(CommandError::QueueFull {
                limit: MAX_PENDING_COMMANDS,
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

    /// Apply all queued commands in order, then finalize evidence once the
    /// session has been destroyed.
    pub fn drain_commands(&mut self) -> Vec<CommandOutcome> {
        let mut outcomes = Vec::new();
        while let Some(pending) = self.queue.pop_front() {
            outcomes.push(self.apply(pending));
        }
        if self.state == SessionState::Destroyed && self.auto_finalize_evidence {
            if let Err(error) = self.finalize_evidence() {
                if self.exit_code == 0 {
                    self.exit_code = 1;
                }
                let detail = format!("evidence finalize failed: {error}");
                tracing::error!(target: "control", "{detail}");
                self.push_event("session.error", Audience::User, None, Some(detail));
            }
        }
        outcomes
    }

    fn apply(&mut self, pending: PendingCommand) -> CommandOutcome {
        let correlation_id = format!("cmd-{}", pending.id.0);
        let encoded_args = crate::replay::encode_command_args(&pending.args);
        let command_event = self.record_timeline_event_inner(
            "control.command",
            Some(&correlation_id),
            None,
            format!(
                "request_id={} name={} audience={} args={}",
                pending.id.0,
                pending.name,
                audience_name(pending.channel),
                encoded_args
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
            args: pending.args,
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
}
