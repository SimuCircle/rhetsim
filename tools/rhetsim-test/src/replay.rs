//! Deterministic replay v1 (A6 RP1) for the test frontend.
//!
//! `rhetsim-test run <source> --replay <evidence.json>` loads a complete,
//! replayable evidence bundle, reruns the same source with the recorded
//! seed/checker/budget and control-command schedule, and compares the
//! canonical evidence digest and canonical timeline. Observed events are
//! ignored. The first canonical divergence is reported as a structured diff.

use crate::report::{ReportContext, ReportPaths};
use rhetsim_cli::cli::args::ParsedArgs;
use rhetsim_cli::cli::{skip_error, usage_error, CliError, EXIT_RUNTIME, EXIT_SKIP_PARTIAL};
use rhetsim_cli::{monitor, source_kind};
use rhetsim_control::replay::{
    compare, ReplayCommand, ReplayComparison, ReplayDiff, ReplayEvidence,
};
use rhetsim_control::{RunDir, RunOptions, SchedulerRuntime, Session, SessionState};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::time::Timeline;
use rhetsim_manifest::ManifestDocument;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{info, warn};

static NEXT_REPLAY_DIR: AtomicU64 = AtomicU64::new(0);

struct TempRunDir(PathBuf);

impl Drop for TempRunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn evidence_checker_mode(expected: &ReplayEvidence) -> Result<CheckerMode, CliError> {
    match expected.checker_mode.as_deref() {
        None => Ok(CheckerMode::Off),
        Some(raw) => rhetsim_cli::parse_checker(raw).ok_or_else(|| {
            CliError::runtime(format!("replay: evidence has unknown checker mode '{raw}'"))
        }),
    }
}

fn infer_quantum_ns(expected: &ReplayEvidence) -> Option<u64> {
    for event in &expected.timeline_events {
        if event.kind != "scheduler.start" && event.kind != "scheduler.quantum" {
            continue;
        }
        for token in event.detail.split_whitespace() {
            if let Some(value) = token
                .strip_prefix("quantum_ns=")
                .or_else(|| token.strip_prefix("budget="))
                .and_then(|value| value.parse::<u64>().ok())
            {
                if value > 0 {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn submit_command(session: &mut Session, command: &ReplayCommand) -> Result<(), CliError> {
    session
        .submit(command.audience, &command.name, Value::Null)
        .map(|_| ())
        .map_err(|error| {
            CliError::runtime(format!(
                "replay: cannot submit recorded command '{}': {error}",
                command.name
            ))
        })
}

fn drain_console_log(
    console: Option<&Arc<dyn rhetsim_core::host::ConsoleIo>>,
    log: &mut Option<std::fs::File>,
) -> Vec<u8> {
    let Some(console) = console else {
        return Vec::new();
    };
    let bytes = console.take_output();
    if let Some(log) = log.as_mut() {
        let _ = log.write_all(&bytes);
        let _ = log.flush();
    }
    bytes
}

struct ReplayOutcome {
    replay: Value,
    executed: bool,
    passed: bool,
    exit_code: i32,
}

fn write_replay_report(
    paths: &Option<ReportPaths>,
    document: &ManifestDocument,
    source: &rhetsim_control::ManifestSource,
    checker_mode: Option<CheckerMode>,
    expected: Option<&ReplayEvidence>,
    outcome: ReplayOutcome,
) -> Result<(), CliError> {
    let ReplayOutcome {
        replay,
        executed,
        passed,
        exit_code,
    } = outcome;
    let Some(paths) = paths else {
        return Ok(());
    };
    let mut context = ReportContext::new(document.name());
    context.source = Some(source_kind(source));
    context.route = Some("platform");
    context.checker = checker_mode.map(monitor::checker_mode_name);
    context.executed = executed;
    context.run_time_ns = expected.and_then(|evidence| evidence.run_time_ns);
    context.quantum_ns = expected.and_then(|evidence| evidence.quantum_ns);
    context.replay = Some(replay);
    crate::report::write(paths, &context, passed, exit_code)
        .map(|_| ())
        .map_err(CliError::runtime)
}

fn error_comparison(
    expected: &ReplayEvidence,
    field: &str,
    expected_value: Value,
    actual_value: Value,
    message: String,
) -> ReplayComparison {
    ReplayComparison {
        matched: false,
        digest_match: false,
        timeline_match: false,
        expected_digest: expected.evidence_digest.clone(),
        actual_digest: "<not run: replay input mismatch>".to_string(),
        expected_timeline_digest: expected.timeline_digest.clone(),
        actual_timeline_digest: None,
        expected_events: expected.timeline_events.len(),
        actual_events: 0,
        first_divergence: Some(ReplayDiff {
            kind: "replay_input".to_string(),
            field: Some(field.to_string()),
            index: None,
            expected: expected_value,
            actual: actual_value,
            message,
        }),
    }
}

pub(crate) fn run(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &ParsedArgs,
    diag: &rhetsim_cli::cli::logging::Options,
    evidence_path: &Path,
    markers: &[String],
) -> Result<(), CliError> {
    if parsed.str("--monitor").is_some()
        || parsed.str("--dev-monitor").is_some()
        || parsed.str("--run-dir").is_some()
    {
        return Err(usage_error(
            "--replay cannot be combined with --monitor, --dev-monitor or --run-dir",
        ));
    }
    if parsed.flag("--dry-run") {
        return Err(usage_error("--replay cannot be combined with --dry-run"));
    }
    if parsed.flag("--mttcg") {
        return Err(usage_error(
            "--replay cannot be combined with --mttcg (MTTCG runs are not replayable)",
        ));
    }
    let report_paths = ReportPaths::from_args(parsed)?;
    let expected = match ReplayEvidence::load(evidence_path) {
        Ok(expected) => expected,
        Err(error) => {
            let message = format!("replay: {error}");
            let _ = write_replay_report(
                &report_paths,
                document,
                source,
                None,
                None,
                ReplayOutcome {
                    replay: json!({"status": "error", "matched": false, "reason": message}),
                    executed: false,
                    passed: false,
                    exit_code: EXIT_RUNTIME,
                },
            );
            return Err(CliError::runtime(message));
        }
    };

    if let Some(reason) = expected.skip_reason() {
        let _ = write_replay_report(
            &report_paths,
            document,
            source,
            evidence_checker_mode(&expected).ok(),
            Some(&expected),
            ReplayOutcome {
                replay: json!({"status": "skipped", "matched": false, "reason": reason}),
                executed: false,
                passed: false,
                exit_code: EXIT_SKIP_PARTIAL,
            },
        );
        return Err(skip_error(format!("replay skipped: {reason}")));
    }
    if let Some(backend) = expected.backend.as_deref() {
        if backend != "platform" {
            let reason = format!("unsupported replay backend '{backend}' (expected platform)");
            let _ = write_replay_report(
                &report_paths,
                document,
                source,
                evidence_checker_mode(&expected).ok(),
                Some(&expected),
                ReplayOutcome {
                    replay: json!({"status": "skipped", "matched": false, "reason": reason}),
                    executed: false,
                    passed: false,
                    exit_code: EXIT_SKIP_PARTIAL,
                },
            );
            return Err(skip_error(format!("replay skipped: {reason}")));
        }
    }
    if !expected.timeline_present {
        let message =
            "replay: evidence bundle has no timeline.jsonl for canonical timeline comparison"
                .to_string();
        let _ = write_replay_report(
            &report_paths,
            document,
            source,
            evidence_checker_mode(&expected).ok(),
            Some(&expected),
            ReplayOutcome {
                replay: json!({"status": "error", "matched": false, "reason": message}),
                executed: false,
                passed: false,
                exit_code: EXIT_RUNTIME,
            },
        );
        return Err(CliError::runtime(message));
    }

    let checker_mode = evidence_checker_mode(&expected)?;
    if parsed.str("--seed").is_some() {
        let seed = parsed.num_checked("--seed", 0)?;
        if seed != expected.seed {
            return Err(usage_error(format!(
                "--replay uses the evidence seed {} (got --seed {seed})",
                expected.seed
            )));
        }
    }
    if let Some(raw) = parsed.str("--checker") {
        let mode = rhetsim_cli::parse_checker(&raw).ok_or_else(|| {
            usage_error(format!(
                "unknown checker mode '{raw}' (expected off, warn or fail)"
            ))
        })?;
        if mode != checker_mode {
            return Err(usage_error(format!(
                "--replay uses the evidence checker mode {} (got --checker {raw})",
                monitor::checker_mode_name(checker_mode)
            )));
        }
    }

    let preparation = rhetsim_cli::boot::platform::RunPreparation::new(
        document,
        manifest_dir,
        parsed,
        diag,
        rhetsim_cli::boot::platform::BootPreparationOptions {
            interactive: true,
            session_mode: true,
            max_reboots: 0,
        },
        None,
    )?;
    let document = &preparation.document;
    let actual_manifest_digest = monitor::manifest_digest(document);
    if expected.manifest_digest != actual_manifest_digest {
        let comparison = error_comparison(
            &expected,
            "manifest_digest",
            json!(expected.manifest_digest),
            json!(actual_manifest_digest),
            format!(
                "replay input 'manifest_digest' differs: expected {}, actual {}",
                json!(expected.manifest_digest),
                json!(actual_manifest_digest)
            ),
        );
        write_replay_report(
            &report_paths,
            document,
            source,
            Some(checker_mode),
            Some(&expected),
            ReplayOutcome {
                replay: comparison.to_json(),
                executed: false,
                passed: false,
                exit_code: EXIT_RUNTIME,
            },
        )?;
        println!("replay: mismatch ({})", comparison.mismatch_message());
        return Err(CliError::runtime(comparison.mismatch_message()));
    }

    let quantum_ns = expected
        .quantum_ns
        .or_else(|| infer_quantum_ns(&expected))
        .unwrap_or(monitor::MONITOR_QUANTUM_NS);
    let run_time_ns = expected.run_time_ns.unwrap_or(0);
    let timeline = Timeline::handle(expected.seed);
    let options = RunOptions {
        run_time_ns,
        quantum_ns,
        steps: preparation.boot_steps(),
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode,
        timeline: Some(Arc::clone(&timeline)),
    };
    let built = match preparation.build_platform(checker_mode, options.timeline.clone()) {
        Ok(built) => built,
        Err(error) => {
            let message = format!("replay: platform build failed: {error}");
            let _ = write_replay_report(
                &report_paths,
                document,
                source,
                Some(checker_mode),
                Some(&expected),
                ReplayOutcome {
                    replay: json!({"status": "error", "matched": false, "reason": message}),
                    executed: false,
                    passed: false,
                    exit_code: EXIT_RUNTIME,
                },
            );
            return Err(CliError::runtime(message));
        }
    };

    let replay_dir = std::env::temp_dir().join(format!(
        "rhetsim-replay-{}-{}",
        std::process::id(),
        NEXT_REPLAY_DIR.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&replay_dir);
    let _cleanup = TempRunDir(replay_dir.clone());
    let run_dir = RunDir::new(&replay_dir);

    let mut session = Session::with_builtins();
    session.set_label(document.name());
    session.attach_timeline(Arc::clone(&timeline));
    let mut metadata = monitor::evidence_metadata(
        document,
        &built,
        checker_mode,
        Some(source_kind(source)),
        expected.seed,
        expected.run_time_ns,
        expected.quantum_ns,
    );
    // The source kind is a metadata label; keep the original bundle's label so
    // replaying a manifest-scoped bundle through the shared `run` command still
    // reproduces the same canonical evidence and timeline.
    metadata.source = expected.source.clone().or(metadata.source);
    session.set_evidence_metadata(metadata.clone());
    session.set_run_dir(run_dir.clone()).map_err(|error| {
        CliError::runtime(format!(
            "replay: create run directory '{}': {error}",
            run_dir.root().display()
        ))
    })?;
    info!(target: "monitor", "Replay run directory: {}", run_dir.root().display());
    monitor::record_start_and_topology(&mut session, document, &metadata, &built);

    let catalog = rhetsim_cli::catalog().ok();
    let console = monitor::find_console(&built.platform, catalog.as_ref());
    let mut console_log = match std::fs::File::create(run_dir.logs_dir().join("console.log")) {
        Ok(file) => Some(file),
        Err(error) => {
            warn!(target: "console", "failed to create console log: {error}");
            None
        }
    };
    if let Some(console) = &console {
        console.set_console(false);
    }
    session.set_console_available(console.is_some());
    session.attach_runtime(Box::new(SchedulerRuntime::new(built, &options, 0)));
    session.run();

    let commands = expected.commands.clone();
    let mut command_index = 0;
    while command_index < commands.len() && commands[command_index].step == 0 {
        submit_command(&mut session, &commands[command_index])?;
        command_index += 1;
    }
    let budget = quantum_ns.clamp(1, monitor::MONITOR_QUANTUM_NS);
    let mut marker_scanner = monitor::MarkerScanner::default();
    for step in 1..=expected.session_steps {
        while command_index < commands.len() && commands[command_index].step == step {
            submit_command(&mut session, &commands[command_index])?;
            command_index += 1;
        }
        if let Err(error) = session.tick(budget) {
            let message = format!("replay: simulation failed: {error}");
            let _ = write_replay_report(
                &report_paths,
                document,
                source,
                Some(checker_mode),
                Some(&expected),
                ReplayOutcome {
                    replay: json!({"status": "error", "matched": false, "reason": message}),
                    executed: true,
                    passed: false,
                    exit_code: EXIT_RUNTIME,
                },
            );
            return Err(CliError::runtime(message));
        }
        let bytes = drain_console_log(console.as_ref(), &mut console_log);
        marker_scanner.feed(&bytes, markers, &mut session);
        if session.state() == SessionState::Destroyed {
            break;
        }
        if session.reset_requested() {
            break;
        }
    }
    if command_index != commands.len() {
        let message = format!(
            "replay: {} recorded control command(s) were not scheduled within {} step(s)",
            commands.len() - command_index,
            expected.session_steps
        );
        let _ = write_replay_report(
            &report_paths,
            document,
            source,
            Some(checker_mode),
            Some(&expected),
            ReplayOutcome {
                replay: json!({"status": "error", "matched": false, "reason": message}),
                executed: true,
                passed: false,
                exit_code: EXIT_RUNTIME,
            },
        );
        return Err(CliError::runtime(message));
    }
    let bytes = drain_console_log(console.as_ref(), &mut console_log);
    marker_scanner.feed(&bytes, markers, &mut session);
    marker_scanner.flush(markers, &mut session);
    session.shutdown();
    if session.checker_failed() {
        session.set_exit_code(1);
    }
    match session.finalize_evidence() {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Err(CliError::runtime(
                "replay: evidence was not finalized by the replay run".to_string(),
            ));
        }
        Err(error) => {
            return Err(CliError::runtime(format!("replay: {error}")));
        }
    }
    let actual = match ReplayEvidence::load(&run_dir.evidence_path()) {
        Ok(actual) => actual,
        Err(error) => {
            let message = format!("replay: load replay evidence: {error}");
            let _ = write_replay_report(
                &report_paths,
                document,
                source,
                Some(checker_mode),
                Some(&expected),
                ReplayOutcome {
                    replay: json!({"status": "error", "matched": false, "reason": message}),
                    executed: true,
                    passed: false,
                    exit_code: EXIT_RUNTIME,
                },
            );
            return Err(CliError::runtime(message));
        }
    };
    let comparison = compare(&expected, &actual);
    let replay_value = comparison.to_json();
    write_replay_report(
        &report_paths,
        document,
        source,
        Some(checker_mode),
        Some(&expected),
        ReplayOutcome {
            replay: replay_value,
            executed: true,
            passed: comparison.matched,
            exit_code: if comparison.matched { 0 } else { EXIT_RUNTIME },
        },
    )?;
    if comparison.matched {
        println!(
            "replay: matched ({} canonical events, digest {})",
            comparison.expected_events, comparison.expected_digest
        );
        Ok(())
    } else {
        println!("replay: mismatch ({})", comparison.mismatch_message());
        Err(CliError::runtime(comparison.mismatch_message()))
    }
}
