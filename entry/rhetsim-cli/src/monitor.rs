//! Interactive stdio control monitor for generic manifest sessions.
//!
//! The guest UART and the control monitor share stdin. Guest output is drained
//! from the UART each tick; `Ctrl-A c` switches the input between the guest
//! console and the monitor, and `Ctrl-A x` shuts the session down. Commands are
//! queued by the reader thread and applied by [`Session::tick`] at a step
//! boundary.

use crate::cli::args::ParsedArgs;
use crate::dev_monitor::DevMonitor;
use crate::qmp_monitor::QmpMonitor;
use rhetsim_control::{
    Audience, BuiltPlatform, CommandOutcome, EvidenceMetadata, RunDir, RunOptions,
    SchedulerRuntime, Session, SessionState,
};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::host::ConsoleIo;
use rhetsim_core::time::Timeline;
use rhetsim_manifest::ManifestDocument;
use rhetsim_realizer::Platform;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};

/// Longest scheduler budget between two input polls.
pub(crate) const MONITOR_QUANTUM_NS: u64 = 1_000_000;
/// Idle poll interval when the session is stopped or has no executable units.
const IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InputMode {
    Console,
    Monitor,
}

struct InputState {
    mode: InputMode,
    line: String,
    lines: VecDeque<String>,
    quit: bool,
    eof: bool,
}

type SharedInput = Arc<Mutex<InputState>>;

/// Run a manifest document as an interactive Session.
///
/// `stdio` enables the stdio user monitor; `dev_monitor` is an optional
/// `unix:<path>` developer socket. Returns whether the platform had executable
/// units.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    preparation: &crate::boot::platform::RunPreparation,
    parsed: &ParsedArgs,
    checker_mode: CheckerMode,
    options: &RunOptions,
    stdio: bool,
    dev_monitor: Option<&str>,
    qmp_socket: Option<&str>,
    time_limit: Option<u64>,
    source: Option<&'static str>,
    markers: &[String],
) -> Result<bool, String> {
    let document = &preparation.document;
    let dev = match dev_monitor {
        Some(spec) => Some(DevMonitor::bind(spec)?),
        None => None,
    };
    if let Some(dev) = &dev {
        info!(
            target: "monitor",
            "Dev monitor: {}",
            dev.path().display()
        );
    }
    let qmp = match qmp_socket {
        Some(spec) => Some(QmpMonitor::bind(spec)?),
        None => None,
    };
    if let Some(qmp) = &qmp {
        info!(target: "monitor", "QMP monitor: {}", qmp.path().display());
    }
    let timeline = options
        .timeline
        .clone()
        .unwrap_or_else(|| Timeline::handle(parsed.num("--seed", 0)));
    let mut runtime_options = options.clone();
    runtime_options.timeline = Some(Arc::clone(&timeline));
    let built = preparation.build_platform(checker_mode, runtime_options.timeline.clone())?;
    let executed = !built.exec_units.is_empty() || !built.free_running.is_empty();
    let checker = built.checker.clone();
    let console = find_console(&built.platform);

    let session_id = format!("{}-{}", document.name(), std::process::id());
    let run_dir = match parsed.str("--run-dir") {
        Some(path) => RunDir::new(path),
        None => RunDir::for_session(&session_id),
    };
    let live_kinds = live_unit_kinds(&built.platform);
    let reserved_kinds = crate::composition::catalog::base_known_kinds()
        .map_err(|error| format!("build IP reservation set: {error}"))?;
    let ip_session = crate::composition::plugins::build_ip_session(live_kinds, reserved_kinds)
        .map_err(|error| format!("open IP library: {error}"))?;
    let preloaded_ips = ip_session.preloaded_records();
    let mut session = Session::with_builtins_and_ip(ip_session);
    session.set_label(document.name());
    session.attach_timeline(Arc::clone(&timeline));
    let metadata = evidence_metadata(
        document,
        &built,
        checker_mode,
        source,
        parsed.num("--seed", 0),
        Some(options.run_time_ns),
        Some(options.quantum_ns),
    );
    session.set_evidence_metadata(metadata.clone());
    session.set_run_dir(run_dir.clone()).map_err(|error| {
        format!(
            "create run directory '{}': {error}",
            run_dir.root().display()
        )
    })?;
    info!(
        target: "monitor",
        "Run directory: {}",
        run_dir.root().display()
    );
    record_start_and_topology(&mut session, document, &metadata, &built);
    for record in &preloaded_ips {
        let detail = format!("{} origin=startup", record.event_detail());
        session.record_event_correlated("ip.loaded", "ip", detail.clone());
        session.emit_event("ip.loaded", Audience::Dev, Some(detail));
    }

    let mut console_log = match std::fs::File::create(run_dir.logs_dir().join("console.log")) {
        Ok(file) => Some(file),
        Err(error) => {
            warn!(target: "console", "failed to create console log: {error}");
            None
        }
    };
    if let Some(console) = &console {
        // The monitor drains UART output itself so guest bytes can be logged
        // and cannot interleave with command responses inside the UART write.
        console.set_console(false);
    }
    if parsed.flag("--monitor-json") {
        // JSON monitor mode keeps stdout pure JSON lines; raw guest console
        // bytes stay in logs/console.log (and the UART output buffer).
        mute_console_output(&built.platform);
    }
    if console.is_none() && stdio {
        info!(target: "monitor", "No console found; the monitor owns stdin.");
    }

    let json = parsed.flag("--monitor-json");
    let shared = Arc::new(Mutex::new(InputState {
        // JSON monitor mode keeps stdout command-oriented; interactive text
        // monitor starts on the guest console and switches with Ctrl-A c.
        mode: if console.is_some() && !json {
            InputMode::Console
        } else {
            InputMode::Monitor
        },
        line: String::new(),
        lines: VecDeque::new(),
        quit: false,
        eof: false,
    }));
    if stdio || console.is_some() {
        spawn_stdin(Arc::clone(&shared), console.clone(), stdio);
    }

    session.set_console_available(console.is_some());
    session.attach_runtime(Box::new(SchedulerRuntime::new(built, &runtime_options, 0)));
    session.run();

    let budget = options.quantum_ns.clamp(1, MONITOR_QUANTUM_NS);
    let mut last_mode = current_mode(&shared);
    let mut prompt_due = stdio && last_mode == InputMode::Monitor;

    let mut failure: Option<String> = None;
    let mut dev_pending: BTreeMap<u64, (u64, Option<u64>)> = BTreeMap::new();
    let mut qmp_pending: BTreeMap<u64, QmpPending> = BTreeMap::new();
    let mut marker_scanner = MarkerScanner::default();
    loop {
        let (lines, quit, eof) = take_input(&shared);
        for line in &lines {
            submit_line(&mut session, line, json);
        }
        for request in qmp
            .as_ref()
            .map(|qmp| qmp.take_requests())
            .unwrap_or_default()
        {
            if let Some(qmp) = &qmp {
                handle_qmp_request(&mut session, qmp, request, &mut qmp_pending);
            }
        }
        for request in dev
            .as_ref()
            .map(|dev| dev.take_requests())
            .unwrap_or_default()
        {
            match session.submit(Audience::Dev, &request.command, request.args) {
                Ok(id) => {
                    dev_pending.insert(id.0, (request.client, request.id));
                }
                Err(error) => {
                    if let Some(dev) = &dev {
                        dev.respond(
                            request.client,
                            json!({
                                "schema_version": 1,
                                "id": request.id,
                                "name": request.command,
                                "error": error.to_string(),
                            }),
                        );
                    }
                }
            }
        }

        let outcomes = match session.tick(budget) {
            Ok(outcomes) => outcomes,
            Err(error) => {
                if let Some(dev) = &dev {
                    for (request_id, (client, client_id)) in std::mem::take(&mut dev_pending) {
                        dev.respond(
                            client,
                            json!({
                                "schema_version": 1,
                                "id": client_id,
                                "request_id": request_id,
                                "error": format!("simulation failed: {error}"),
                            }),
                        );
                    }
                }
                if let Some(qmp) = &qmp {
                    for (_, pending) in std::mem::take(&mut qmp_pending) {
                        qmp.respond_error(
                            pending.client,
                            "GenericError",
                            format!("simulation failed: {error}"),
                        );
                    }
                }
                failure = Some(format!("simulation failed: {error}"));
                session.set_exit_code(1);
                session.shutdown();
                break;
            }
        };
        let console_bytes = drain_console(console.as_ref(), &mut console_log, !json);
        marker_scanner.feed(&console_bytes, markers, &mut session);
        for outcome in &outcomes {
            if outcome.name == "console" && outcome.result.is_ok() && console.is_some() {
                let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
                state.mode = InputMode::Console;
            }
            if stdio {
                print_outcome(outcome, json);
            }
            if let Some(dev) = &dev {
                if let Some((client, client_id)) = dev_pending.remove(&outcome.request_id.0) {
                    let response = match &outcome.result {
                        Ok(value) => json!({
                            "schema_version": 1,
                            "id": client_id,
                            "request_id": outcome.request_id.0,
                            "name": outcome.name,
                            "result": value,
                        }),
                        Err(error) => json!({
                            "schema_version": 1,
                            "id": client_id,
                            "request_id": outcome.request_id.0,
                            "name": outcome.name,
                            "error": error.to_string(),
                        }),
                    };
                    dev.respond(client, response);
                }
            }
            if let Some(qmp) = &qmp {
                if let Some(pending) = qmp_pending.remove(&outcome.request_id.0) {
                    match &outcome.result {
                        Ok(value) => {
                            let result = match pending.kind {
                                QmpPendingKind::Status => qmp_status_result(value),
                                _ => json!({}),
                            };
                            qmp.respond_result(pending.client, result);
                            if pending.kind == QmpPendingKind::Powerdown {
                                qmp.broadcast_event("POWERDOWN", json!({}));
                            }
                        }
                        Err(error) => {
                            qmp.respond_error(pending.client, "GenericError", error.to_string())
                        }
                    }
                }
            }
        }
        let events = session.take_events();
        dispatch_events(&events, dev.as_ref(), qmp.as_ref(), stdio && json);

        if session.state() == SessionState::Destroyed {
            break;
        }
        if quit || (stdio && eof) {
            session.shutdown();
            break;
        }
        if let Some(limit) = time_limit {
            if session.last_sim_ns().unwrap_or(0) >= limit {
                session.shutdown();
                break;
            }
        }
        if session.reset_requested() {
            warn!(
                target: "monitor",
                "guest reset requested; interactive reboots are not supported, shutting down"
            );
            session.shutdown();
            break;
        }

        let mode = current_mode(&shared);
        if prompt_due {
            if stdio && mode == InputMode::Monitor && !json {
                print_prompt();
            }
            prompt_due = false;
            last_mode = mode;
        } else if mode != last_mode {
            if stdio && !json {
                println!();
                if mode == InputMode::Monitor {
                    print_prompt();
                }
            }
            last_mode = mode;
        } else if stdio && mode == InputMode::Monitor && !lines.is_empty() && !json {
            print_prompt();
        }

        if session.state() == SessionState::Stopped || !executed {
            std::thread::sleep(IDLE_POLL);
        }
    }

    let console_bytes = drain_console(console.as_ref(), &mut console_log, !json);
    marker_scanner.feed(&console_bytes, markers, &mut session);
    marker_scanner.flush(markers, &mut session);
    let aborted = failure.is_some();
    session.shutdown();
    if session.checker_failed() {
        session.set_exit_code(1);
        if failure.is_none() {
            failure = session.checker_failure_message();
        }
    }
    let finalized = if aborted {
        session.set_exit_code(1);
        session.finalize_partial_evidence()
    } else {
        session.finalize_evidence()
    };
    match finalized {
        Ok(Some(path)) => {
            if stdio && !json {
                println!("evidence: {}", path.display());
            }
        }
        Ok(None) => {}
        Err(error) => {
            error!(target: "monitor", "{error}");
            if failure.is_none() {
                failure = Some(error);
            }
        }
    }
    let final_events = session.take_events();
    dispatch_events(&final_events, dev.as_ref(), qmp.as_ref(), stdio && json);
    if let Some(dev) = &dev {
        dev.close();
    }
    if let Some(qmp) = &qmp {
        qmp.close();
    }
    crate::report_checker(checker.as_ref());

    match failure {
        Some(error) => Err(error),
        None => Ok(executed),
    }
}

fn live_unit_kinds(platform: &Platform) -> BTreeMap<String, usize> {
    let mut kinds = BTreeMap::new();
    for unit in platform.all_units() {
        if let Ok(guard) = unit.lock() {
            *kinds.entry(guard.kind().to_string()).or_insert(0) += 1;
        }
    }
    kinds
}

/// Record the deterministic run-start and topology timeline events.
pub(crate) fn record_start_and_topology(
    session: &mut Session,
    document: &ManifestDocument,
    metadata: &EvidenceMetadata,
    built: &BuiltPlatform,
) {
    session.record_event_correlated(
        "session.start",
        "run",
        format!(
            "manifest={} source={} backend={} seed={} checker_mode={} replayable={}",
            document.name(),
            metadata.source.as_deref().unwrap_or("-"),
            metadata.backend.as_deref().unwrap_or("-"),
            metadata.seed,
            metadata.checker_mode.as_deref().unwrap_or("-"),
            metadata.replayable
        ),
    );
    session.record_event_correlated(
        "topology.platform",
        "topology",
        format!(
            "name={} domains={} units={} executable_units={} scopes={} boundaries={}",
            built.platform.name,
            built.platform.domains.len(),
            built.platform.all_units().len(),
            built.exec_units.len(),
            built.scopes.len(),
            built.platform.boundaries().len()
        ),
    );
    for domain in &built.platform.domains {
        session.record_event_correlated(
            "topology.domain",
            "topology",
            format!(
                "path={} units={}",
                domain.path.as_str(),
                domain.units.inner().all_units().len()
            ),
        );
    }
    for scope in &built.scopes {
        session.record_event_correlated(
            "topology.scope",
            "topology",
            format!(
                "id={} mode={} units={} exec_units={}",
                scope.id,
                scope.mode.name(),
                scope.units.len(),
                scope.exec_units
            ),
        );
    }
    if let Some(hotplug) = &built.hotplug {
        for slot in hotplug.snapshot().slots {
            session.record_event_correlated(
                "topology.slot",
                "topology",
                format!(
                    "id={} template={} presence={} power={} attention={} state={}",
                    slot.id,
                    slot.template,
                    slot.presence.name(),
                    slot.power.name(),
                    slot.attention.name(),
                    slot.state.name()
                ),
            );
        }
    }
}

pub(crate) fn manifest_digest(document: &ManifestDocument) -> Option<String> {
    let expanded = crate::expand_document(document).ok()?;
    let canonical = expanded.canonicalized().ok()?;
    let toml = canonical.to_toml().ok()?;
    Some(rhetsim_core::digest::sha256_prefixed(toml.as_bytes()))
}

pub(crate) fn checker_mode_name(mode: CheckerMode) -> &'static str {
    match mode {
        CheckerMode::Off => "off",
        CheckerMode::Warn => "warn",
        CheckerMode::Fail => "fail",
    }
}

pub(crate) fn evidence_metadata(
    document: &ManifestDocument,
    built: &BuiltPlatform,
    checker_mode: CheckerMode,
    source: Option<&'static str>,
    seed: u64,
    run_time_ns: Option<u64>,
    quantum_ns: Option<u64>,
) -> EvidenceMetadata {
    let mut metadata = EvidenceMetadata {
        manifest_digest: manifest_digest(document),
        source: source.map(str::to_string),
        backend: Some("platform".to_string()),
        seed,
        checker_mode: Some(checker_mode_name(checker_mode).to_string()),
        run_time_ns,
        quantum_ns,
        replayable: built.is_replayable(),
        component_pins: std::collections::BTreeMap::new(),
        env: std::collections::BTreeMap::new(),
    };
    metadata.component_pins.insert(
        "rhetsim".to_string(),
        crate::options_generated::BUILD_COMMIT.to_string(),
    );
    metadata.env.insert(
        "RHETSIM_BUILD_VERSION".to_string(),
        crate::options_generated::VERSION.to_string(),
    );
    metadata.env.insert(
        "RHETSIM_BUILD_COMMIT".to_string(),
        crate::options_generated::BUILD_COMMIT.to_string(),
    );
    metadata.env.insert(
        "RHETSIM_SIMULATOR_PIN".to_string(),
        crate::options_generated::SIMULATOR_PIN.to_string(),
    );
    metadata
}

fn current_mode(shared: &SharedInput) -> InputMode {
    shared
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .mode
}

fn take_input(shared: &SharedInput) -> (Vec<String>, bool, bool) {
    let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
    let lines = state.lines.drain(..).collect();
    (lines, state.quit, state.eof)
}

fn spawn_stdin(shared: SharedInput, console: Option<Arc<dyn ConsoleIo>>, stdio: bool) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 128];
        let mut ctrl_a = false;
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
                    state.eof = true;
                    break;
                }
                Ok(n) => {
                    if !stdio {
                        if let Some(console) = &console {
                            console.push_input(&buf[..n]);
                        }
                        continue;
                    }
                    for &byte in &buf[..n] {
                        if ctrl_a {
                            ctrl_a = false;
                            match byte {
                                b'c' | b'C' => {
                                    if console.is_some() {
                                        let mut state = shared
                                            .lock()
                                            .unwrap_or_else(|error| error.into_inner());
                                        state.mode = match state.mode {
                                            InputMode::Console => InputMode::Monitor,
                                            InputMode::Monitor => InputMode::Console,
                                        };
                                    }
                                }
                                b'x' | b'X' => {
                                    let mut state =
                                        shared.lock().unwrap_or_else(|error| error.into_inner());
                                    state.quit = true;
                                    return;
                                }
                                _ => {
                                    if let Some(console) = &console {
                                        console.push_input(&[0x01, byte]);
                                    }
                                }
                            }
                            continue;
                        }
                        if byte == 0x01 {
                            ctrl_a = true;
                            continue;
                        }
                        let monitor = shared
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .mode
                            == InputMode::Monitor;
                        if monitor {
                            let mut state =
                                shared.lock().unwrap_or_else(|error| error.into_inner());
                            match byte {
                                b'\r' | b'\n' => {
                                    let line = std::mem::take(&mut state.line);
                                    if !line.trim().is_empty() {
                                        state.lines.push_back(line);
                                    }
                                }
                                0x7f | 0x08 => {
                                    state.line.pop();
                                }
                                0x03 => state.line.clear(),
                                0x04 => {
                                    state.quit = true;
                                    return;
                                }
                                byte if (0x20..0x7f).contains(&byte) => {
                                    state.line.push(byte as char);
                                }
                                _ => {}
                            }
                        } else if let Some(console) = &console {
                            console.push_input(&[byte]);
                        }
                    }
                }
                Err(_) => {
                    let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
                    state.eof = true;
                    break;
                }
            }
        }
    });
}

fn mute_console_output(platform: &Platform) {
    for domain in &platform.domains {
        for unit in domain.units.inner().all_units() {
            if let Ok(mut guard) = unit.lock() {
                let _ = guard.set_property("console", "off");
            }
        }
    }
}

pub(crate) fn find_console(platform: &Platform) -> Option<Arc<dyn ConsoleIo>> {
    let mut first = None;
    let mut uart0 = None;
    for domain in &platform.domains {
        for unit in domain.units.inner().all_units() {
            let Ok(guard) = unit.lock() else {
                continue;
            };
            let Some(console) = guard.console_io() else {
                continue;
            };
            if guard.id().as_str() == "uart0" || guard.id().as_str().ends_with(".uart0") {
                uart0 = Some(console);
            } else if first.is_none() {
                first = Some(console);
            }
        }
    }
    uart0.or(first)
}

fn drain_console(
    console: Option<&Arc<dyn ConsoleIo>>,
    log: &mut Option<std::fs::File>,
    emit_stdout: bool,
) -> Vec<u8> {
    let Some(console) = console else {
        return Vec::new();
    };
    let bytes = console.take_output();
    if bytes.is_empty() {
        return bytes;
    }
    if let Some(log) = log.as_mut() {
        let _ = log.write_all(&bytes);
        let _ = log.flush();
    }
    if emit_stdout {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(&bytes);
        let _ = stdout.flush();
    }
    bytes
}

#[derive(Default)]
pub(crate) struct MarkerScanner {
    pending: Vec<u8>,
    seen: BTreeSet<String>,
}

impl MarkerScanner {
    pub(crate) fn feed(&mut self, bytes: &[u8], markers: &[String], session: &mut Session) {
        if markers.is_empty() {
            return;
        }
        self.pending.extend_from_slice(bytes);
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=position).collect();
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.match_line(&line, markers, session);
        }
        if self.pending.len() > 65_536 {
            let keep = self.pending.len().saturating_sub(4_096);
            self.pending.drain(..keep);
        }
    }

    pub(crate) fn flush(&mut self, markers: &[String], session: &mut Session) {
        if markers.is_empty() || self.pending.is_empty() {
            return;
        }
        let mut line = std::mem::take(&mut self.pending);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        self.match_line(&line, markers, session);
    }

    fn match_line(&mut self, line: &[u8], markers: &[String], session: &mut Session) {
        for marker in markers {
            if !self.seen.contains(marker) && line == marker.as_bytes() {
                self.seen.insert(marker.clone());
                session.record_event_correlated("boot.marker", "boot", format!("marker={marker}"));
            }
        }
    }
}

fn submit_line(session: &mut Session, line: &str, json: bool) {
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

fn print_prompt() {
    print!("(rhetsim) ");
    let _ = std::io::stdout().flush();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QmpPendingKind {
    Status,
    Stop,
    Cont,
    Powerdown,
    Quit,
}

struct QmpPending {
    client: u64,
    kind: QmpPendingKind,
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
        "system_reset",
        "system_powerdown",
    ];
    Value::Array(
        commands
            .iter()
            .map(|name| json!({ "name": name }))
            .collect(),
    )
}

fn qmp_status_result(value: &Value) -> Value {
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

fn handle_qmp_request(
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
        "system_reset" => {
            qmp.respond_result(client, json!({}));
            qmp.broadcast_event("RESET", json!({}));
        }
        other => qmp.respond_error(
            client,
            "CommandNotFound",
            format!("QMP command '{other}' is not supported"),
        ),
    }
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

fn print_outcome(outcome: &CommandOutcome, json: bool) {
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
            "state={} step={} queued={} now_ns={} label={} run_dir={}",
            value["state"].as_str().unwrap_or(""),
            value["step"],
            value["queued"],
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
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_scanner_records_boot_marker_once_across_chunks() {
        let mut session = Session::with_builtins();
        let mut scanner = MarkerScanner::default();
        let markers = vec!["RHETSIM_READY".to_string()];
        scanner.feed(b"booting\nRHETSIM_", &markers, &mut session);
        scanner.feed(b"READY\nRHETSIM_READY\n", &markers, &mut session);
        scanner.flush(&markers, &mut session);
        let handle = session.timeline_handle();
        let timeline = handle.lock().unwrap();
        let events: Vec<_> = timeline
            .events()
            .iter()
            .filter(|event| event.kind == "boot.marker")
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].correlation_id.as_deref(), Some("boot"));
        assert_eq!(events[0].detail, "marker=RHETSIM_READY");
    }

    #[test]
    fn marker_scanner_matches_exact_chunked_crlf_lines_and_flushes_tail() {
        let mut session = Session::with_builtins();
        let mut scanner = MarkerScanner::default();
        let markers = vec!["READY".to_string(), "DONE".to_string()];
        scanner.feed(b"prefix READY\r\nREADY extra\r\n", &markers, &mut session);
        let handle = session.timeline_handle();
        assert!(!handle
            .lock()
            .unwrap()
            .events()
            .iter()
            .any(|event| event.kind == "boot.marker"));

        scanner.feed(b"READY\r", &markers, &mut session);
        scanner.feed(b"\nDONE", &markers, &mut session);
        scanner.flush(&markers, &mut session);
        scanner.flush(&markers, &mut session);
        let timeline = handle.lock().unwrap();
        let markers_seen: Vec<&str> = timeline
            .events()
            .iter()
            .filter(|event| event.kind == "boot.marker")
            .map(|event| event.detail.as_str())
            .collect();
        assert_eq!(markers_seen, vec!["marker=READY", "marker=DONE"]);
    }
}
