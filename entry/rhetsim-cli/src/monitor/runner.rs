//! Interactive monitor session run loop.

use crate::cli::args::ParsedArgs;
use crate::dev_monitor::DevMonitor;
use crate::qmp_monitor::QmpMonitor;
use rhetsim_control::{Audience, RunDir, RunOptions, SchedulerRuntime, Session, SessionState};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::host::ExitKind;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::Timeline;
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};

use super::console::{drain_console, find_console, mute_console_output};
use super::input::{current_mode, spawn_stdin, stop_stdin, take_input, InputMode, InputState};
use super::markers::MarkerScanner;
use super::metadata::record_start_and_topology;
use super::output::{dispatch_events, print_outcome, print_prompt, submit_line};
use super::qmp::{handle_qmp_request, qmp_status_result, QmpPending, QmpPendingKind};
use super::MONITOR_QUANTUM_NS;

/// Idle poll interval when the session is stopped or has no executable units.
const IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(2);

/// Parsed request for one interactive monitor session.
pub(crate) struct MonitorRequest<'a> {
    pub(crate) preparation: &'a crate::boot::platform::RunPreparation,
    pub(crate) parsed: &'a ParsedArgs,
    pub(crate) checker_mode: CheckerMode,
    pub(crate) options: &'a RunOptions,
    pub(crate) stdio: bool,
    pub(crate) dev_monitor: Option<&'a str>,
    pub(crate) qmp_socket: Option<&'a str>,
    pub(crate) time_limit: Option<u64>,
    pub(crate) seed: u64,
    pub(crate) source: Option<&'static str>,
    pub(crate) markers: &'a [String],
}

/// Run a manifest document as an interactive Session.
///
/// `stdio` enables the stdio user monitor; `dev_monitor` is an optional
/// `unix:<path>` developer socket. Returns whether the platform had executable
/// units.
pub(crate) fn run(request: MonitorRequest<'_>) -> Result<bool, String> {
    let MonitorRequest {
        preparation,
        parsed,
        checker_mode,
        options,
        stdio,
        dev_monitor,
        qmp_socket,
        time_limit,
        seed,
        source,
        markers,
    } = request;
    let document = &preparation.document;
    crate::signals::reset_shutdown_signal();
    if let Err(error) = crate::signals::install_shutdown_handlers() {
        warn!(target: "monitor", "cannot install shutdown signal handlers: {error}");
    }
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
        .unwrap_or_else(|| Timeline::handle(seed));
    let mut runtime_options = options.clone();
    runtime_options.timeline = Some(Arc::clone(&timeline));
    let built = preparation.build_platform(checker_mode, runtime_options.timeline.clone())?;
    let shared_catalog = built.catalog.clone();
    let executed = !built.exec_units.is_empty() || !built.free_running.is_empty();
    let checker = built.checker.clone();
    let console = find_console(&built.platform, crate::catalog().ok().as_ref());

    let session_id = format!("{}-{}", document.name(), std::process::id());
    let run_dir = match parsed.str("--run-dir") {
        Some(path) => RunDir::new(path),
        None => RunDir::for_session(&session_id),
    };
    let (ip_session, preloaded_ips) = super::metadata::prepare_ip_session()?;
    let mut session = Session::with_builtins_and_ip(ip_session);
    session.attach_catalog(shared_catalog);
    session.set_label(document.name());
    session.attach_timeline(Arc::clone(&timeline));
    let metadata = rhetsim_control::EvidenceMetadata::platform(
        preparation.manifest_digest.clone(),
        preparation.overrides_digest.clone(),
        checker_mode,
        source,
        seed,
        Some(options.run_time_ns),
        Some(options.quantum_ns),
        options.max_reboots,
        built.is_replayable(),
        crate::options_generated::VERSION,
        crate::options_generated::BUILD_COMMIT,
        crate::options_generated::SIMULATOR_PIN,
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
    super::metadata::record_preloaded_ips(&mut session, &preloaded_ips);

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
        stop: false,
    }));
    let mut stdin_thread = None;
    if stdio || console.is_some() {
        stdin_thread = spawn_stdin(Arc::clone(&shared), console.clone(), stdio);
    }

    session.set_console_available(console.is_some());
    session.set_auto_finalize_evidence(false);
    session.attach_runtime(Box::new(SchedulerRuntime::new(built, &runtime_options, 0)));
    if let Err(error) = session.run() {
        stop_stdin(&shared, stdin_thread.take());
        if let Some(dev) = &dev {
            dev.close();
        }
        if let Some(qmp) = &qmp {
            qmp.close();
        }
        return Err(format!("failed to start session: {error}"));
    }

    let budget = options.quantum_ns.clamp(1, MONITOR_QUANTUM_NS);
    let mut last_mode = current_mode(&shared);
    let mut prompt_due = stdio && last_mode == InputMode::Monitor;

    let mut failure: Option<String> = None;
    let mut aborted = false;
    let mut dev_pending: BTreeMap<u64, (u64, Option<u64>)> = BTreeMap::new();
    let mut qmp_pending: BTreeMap<u64, QmpPending> = BTreeMap::new();
    let mut marker_scanner = MarkerScanner::default();
    loop {
        if let Some(signal) = crate::signals::take_shutdown_signal() {
            info!(
                target: "monitor",
                "received signal {signal}; shutting down gracefully"
            );
            if session.state() != SessionState::Destroyed {
                shutdown_session(&mut session, &mut failure, false);
            }
            break;
        }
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
                aborted = true;
                shutdown_session(&mut session, &mut failure, true);
                break;
            }
        };
        let console_bytes = drain_console(console.as_ref(), &mut console_log, !json);
        marker_scanner.feed(&console_bytes, markers, &mut session);
        for outcome in &outcomes {
            if outcome.name == "console" && outcome.result.is_ok() && console.is_some() {
                let mut state = shared.lock_or_recover();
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

        let lifecycle_error = outcomes
            .iter()
            .find(|outcome| {
                matches!(outcome.name, "shutdown" | "stop" | "run") && outcome.result.is_err()
            })
            .and_then(|outcome| outcome.result.as_ref().err().map(ToString::to_string));
        if let Some(error) = lifecycle_error {
            if failure.is_none() {
                failure = Some(error.to_string());
            }
            if session.exit_code() == 0 {
                session.set_exit_code(1);
            }
            if session.state() != SessionState::Destroyed {
                aborted = true;
                shutdown_session(&mut session, &mut failure, true);
            }
            break;
        }
        if session.state() == SessionState::Destroyed {
            break;
        }
        if let Some(request) = session.take_exit_request() {
            match request.kind {
                ExitKind::PowerOff => {
                    info!(target: "monitor", "guest poweroff requested");
                    shutdown_session(&mut session, &mut failure, false);
                }
                ExitKind::Failure => {
                    let message = match request.code {
                        Some(code) => format!("guest reported failure (code {code})"),
                        None => "guest reported failure".to_string(),
                    };
                    if failure.is_none() {
                        failure = Some(message);
                    }
                    session.set_exit_code(1);
                    shutdown_session(&mut session, &mut failure, false);
                }
                ExitKind::Reset => {
                    warn!(
                        target: "monitor",
                        "guest reset requested; interactive reboots are not supported, shutting down"
                    );
                    shutdown_session(&mut session, &mut failure, false);
                }
            }
            break;
        }
        if quit || (stdio && eof) {
            shutdown_session(&mut session, &mut failure, false);
            break;
        }
        if let Some(limit) = time_limit {
            if session.last_sim_ns().unwrap_or(0) >= limit {
                shutdown_session(&mut session, &mut failure, false);
                break;
            }
        }
        if session.reset_requested() {
            warn!(
                target: "monitor",
                "guest reset requested; interactive reboots are not supported, shutting down"
            );
            shutdown_session(&mut session, &mut failure, false);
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

    stop_stdin(&shared, stdin_thread.take());
    let console_bytes = drain_console(console.as_ref(), &mut console_log, !json);
    marker_scanner.feed(&console_bytes, markers, &mut session);
    marker_scanner.flush(markers, &mut session);
    shutdown_session(&mut session, &mut failure, false);
    if let Err(error) = preparation.finish(Some(&timeline)) {
        if failure.is_none() {
            failure = Some(error.message().to_string());
        }
        if session.exit_code() == 0 {
            session.set_exit_code(1);
        }
    }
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
                failure = Some(error.to_string());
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

fn shutdown_session(session: &mut Session, failure: &mut Option<String>, force: bool) {
    let result = if force {
        session.shutdown_force()
    } else {
        session.shutdown()
    };
    if let Err(error) = result {
        match failure {
            Some(existing) => existing.push_str(&format!("; shutdown failed: {error}")),
            None => *failure = Some(format!("shutdown failed: {error}")),
        }
        if session.exit_code() == 0 {
            session.set_exit_code(1);
        }
    }
}
