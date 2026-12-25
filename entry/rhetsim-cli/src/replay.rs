//! Deterministic replay v1 (A6 RP1) driver shared by the main CLI and the
//! test frontend.
//!
//! Replay loads a complete, replayable evidence bundle, reruns the same
//! source with the recorded seed/checker/budget and control-command schedule
//! (including recorded command arguments), then compares the canonical
//! evidence digest and canonical timeline.

use crate::boot::platform::BootPreparationOptions;
use crate::cli::args::ParsedArgs;
use crate::cli::{skip_error, usage_error, CliError, EXIT_RUNTIME, EXIT_SKIP_PARTIAL};
use crate::{monitor, source_kind};
use rhetsim_control::replay::{
    compare, ReplayCommand, ReplayComparison, ReplayDiff, ReplayEvidence,
};
use rhetsim_control::{RunDir, RunOptions, SchedulerRuntime, Session, SessionState};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::host::ExitKind;
use rhetsim_core::time::Timeline;
use rhetsim_manifest::ManifestDocument;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing::info;

static NEXT_REPLAY_DIR: AtomicU64 = AtomicU64::new(0);

struct TempRunDir(PathBuf);

impl Drop for TempRunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Outcome of one replay attempt, including the structured report payload.
pub struct ReplayRun {
    /// Replay report value (`status`, `matched`, digests, first divergence).
    pub replay: Value,
    /// Whether the replay run executed the platform.
    pub executed: bool,
    /// Whether canonical evidence/timeline matched.
    pub passed: bool,
    /// Process exit code class for the outcome.
    pub exit_code: i32,
    /// Checker mode used (or parsed from evidence), when known.
    pub checker_mode: Option<CheckerMode>,
    /// Comparison details when a replay comparison was computed.
    pub comparison: Option<ReplayComparison>,
    /// Final CLI result.
    pub result: Result<(), CliError>,
}

impl ReplayRun {
    fn failed(
        replay: Value,
        executed: bool,
        checker_mode: Option<CheckerMode>,
        error: CliError,
        comparison: Option<ReplayComparison>,
    ) -> Self {
        Self {
            replay,
            executed,
            passed: false,
            exit_code: error.exit_code(),
            checker_mode,
            comparison,
            result: Err(error),
        }
    }
}

fn evidence_checker_mode(expected: &ReplayEvidence) -> Result<CheckerMode, CliError> {
    match expected.checker_mode.as_deref() {
        None => Ok(CheckerMode::Off),
        Some(raw) => crate::parse_checker(raw).ok_or_else(|| {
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
        .submit(command.audience, &command.name, command.args.clone())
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

fn finish_comparison(
    expected: &ReplayEvidence,
    run_dir: &RunDir,
    checker_mode: CheckerMode,
) -> ReplayRun {
    let actual = match ReplayEvidence::load(&run_dir.evidence_path()) {
        Ok(actual) => actual,
        Err(error) => {
            let message = format!("replay: load replay evidence: {error}");
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                true,
                Some(checker_mode),
                CliError::runtime(message),
                None,
            );
        }
    };
    let comparison = compare(expected, &actual);
    let matched = comparison.matched;
    let replay_value = comparison.to_json();
    let result = if matched {
        Ok(())
    } else {
        Err(CliError::runtime(comparison.mismatch_message()))
    };
    ReplayRun {
        replay: replay_value,
        executed: true,
        passed: matched,
        exit_code: if matched { 0 } else { EXIT_RUNTIME },
        checker_mode: Some(checker_mode),
        comparison: Some(comparison),
        result,
    }
}

/// Replay one evidence bundle against `document`.
pub fn run(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &ParsedArgs,
    diag: &crate::cli::logging::Options,
    evidence_path: &Path,
    markers: &[String],
) -> ReplayRun {
    if parsed.str("--monitor").is_some()
        || parsed.str("--dev-monitor").is_some()
        || parsed.str("--qmp").is_some()
        || parsed.str("--run-dir").is_some()
    {
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": "invalid replay options"}),
            false,
            None,
            usage_error(
                "--replay cannot be combined with --monitor, --dev-monitor, --qmp or --run-dir",
            ),
            None,
        );
    }
    if parsed.flag("--dry-run") {
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": "invalid replay options"}),
            false,
            None,
            usage_error("--replay cannot be combined with --dry-run"),
            None,
        );
    }
    if parsed.flag("--mttcg") {
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": "invalid replay options"}),
            false,
            None,
            usage_error("--replay cannot be combined with --mttcg (MTTCG runs are not replayable)"),
            None,
        );
    }
    if parsed.flag("--cross-model") {
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": "invalid replay options"}),
            false,
            None,
            usage_error("--replay cannot be combined with --cross-model"),
            None,
        );
    }
    let expected = match ReplayEvidence::load(evidence_path) {
        Ok(expected) => expected,
        Err(error) => {
            let message = format!("replay: {error}");
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                None,
                CliError::runtime(message),
                None,
            );
        }
    };

    if let Some(reason) = expected.skip_reason() {
        return ReplayRun::failed(
            json!({"status": "skipped", "matched": false, "reason": reason}),
            false,
            evidence_checker_mode(&expected).ok(),
            skip_error(format!("replay skipped: {reason}")),
            None,
        );
    }
    if let Some(backend) = expected.backend.as_deref() {
        if backend != "platform" {
            let reason = format!("unsupported replay backend '{backend}' (expected platform)");
            return ReplayRun::failed(
                json!({"status": "skipped", "matched": false, "reason": reason}),
                false,
                evidence_checker_mode(&expected).ok(),
                skip_error(format!("replay skipped: {reason}")),
                None,
            );
        }
    }
    if !expected.timeline_present {
        let message =
            "replay: evidence bundle has no timeline.jsonl for canonical timeline comparison"
                .to_string();
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": message}),
            false,
            evidence_checker_mode(&expected).ok(),
            CliError::runtime(message),
            None,
        );
    }

    let checker_mode = match evidence_checker_mode(&expected) {
        Ok(mode) => mode,
        Err(error) => {
            let message = error.to_string();
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                None,
                error,
                None,
            );
        }
    };
    if parsed.str("--seed").is_some() {
        let seed = match parsed.num_checked("--seed", 0) {
            Ok(seed) => seed,
            Err(error) => {
                let message = error.to_string();
                return ReplayRun::failed(
                    json!({"status": "error", "matched": false, "reason": message}),
                    false,
                    Some(checker_mode),
                    error,
                    None,
                );
            }
        };
        if seed != expected.seed {
            let message = format!(
                "--replay uses the evidence seed {} (got --seed {seed})",
                expected.seed
            );
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                usage_error(message),
                None,
            );
        }
    }
    if let Some(raw) = parsed.str("--checker") {
        let Some(mode) = crate::parse_checker(&raw) else {
            let message = format!("unknown checker mode '{raw}' (expected off, warn or fail)");
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                usage_error(message),
                None,
            );
        };
        if mode != checker_mode {
            let message = format!(
                "--replay uses the evidence checker mode {} (got --checker {raw})",
                monitor::checker_mode_name(checker_mode)
            );
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                usage_error(message),
                None,
            );
        }
    }

    let batch_replay = expected
        .timeline_events
        .iter()
        .any(|event| event.kind == "session.mode" && event.detail == "mode=batch");
    let preparation = match crate::boot::platform::RunPreparation::new(
        document,
        manifest_dir,
        parsed,
        diag,
        BootPreparationOptions {
            interactive: !batch_replay,
            session_mode: !batch_replay,
            max_reboots: expected.max_reboots,
        },
        None,
    ) {
        Ok(preparation) => preparation,
        Err(error) => {
            let message = error.to_string();
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                CliError::runtime(message),
                None,
            );
        }
    };
    let document = &preparation.document;
    let actual_manifest_digest = preparation.manifest_digest.clone();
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
        let message = comparison.mismatch_message();
        let replay_value = comparison.to_json();
        return ReplayRun {
            replay: replay_value,
            executed: false,
            passed: false,
            exit_code: EXIT_RUNTIME,
            checker_mode: Some(checker_mode),
            comparison: Some(comparison),
            result: Err(CliError::runtime(message)),
        };
    }
    let actual_overrides_digest = preparation.overrides_digest.clone();
    if expected.overrides_digest != actual_overrides_digest {
        let comparison = error_comparison(
            &expected,
            "overrides_digest",
            json!(expected.overrides_digest),
            json!(actual_overrides_digest),
            format!(
                "replay input 'overrides_digest' differs: expected {}, actual {}",
                json!(expected.overrides_digest),
                json!(actual_overrides_digest)
            ),
        );
        let message = comparison.mismatch_message();
        let replay_value = comparison.to_json();
        return ReplayRun {
            replay: replay_value,
            executed: false,
            passed: false,
            exit_code: EXIT_RUNTIME,
            checker_mode: Some(checker_mode),
            comparison: Some(comparison),
            result: Err(CliError::runtime(message)),
        };
    }

    let quantum_ns = expected
        .quantum_ns
        .or_else(|| infer_quantum_ns(&expected))
        .unwrap_or(monitor::MONITOR_QUANTUM_NS);
    let run_time_ns = expected.run_time_ns.unwrap_or(0);
    if batch_replay {
        let replay_dir = std::env::temp_dir().join(format!(
            "rhetsim-replay-{}-{}",
            std::process::id(),
            NEXT_REPLAY_DIR.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&replay_dir);
        let _cleanup = TempRunDir(replay_dir.clone());
        let run_dir = RunDir::new(&replay_dir);
        if let Err(error) = crate::run_document::replay_batch_run(
            &preparation,
            source,
            parsed,
            expected.source.as_deref(),
            checker_mode,
            expected.seed,
            expected.max_reboots,
            run_time_ns,
            quantum_ns,
            &run_dir,
        ) {
            let message = format!("replay: simulation failed: {}", error.message());
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                true,
                Some(checker_mode),
                CliError::runtime(message),
                None,
            );
        }
        return finish_comparison(&expected, &run_dir, checker_mode);
    }
    let timeline = Timeline::handle(expected.seed);
    let options = RunOptions {
        run_time_ns,
        quantum_ns,
        steps: preparation.boot_steps(),
        free_running_max_steps: None,
        max_reboots: expected.max_reboots,
        checker_mode,
        timeline: Some(Arc::clone(&timeline)),
    };
    let built = match preparation.build_platform(checker_mode, options.timeline.clone()) {
        Ok(built) => built,
        Err(error) => {
            let message = format!("replay: platform build failed: {error}");
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                CliError::runtime(message),
                None,
            );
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

    let shared_catalog = built.catalog.clone();
    let (ip_session, preloaded_ips) = match monitor::prepare_ip_session() {
        Ok(prepared) => prepared,
        Err(error) => {
            let message = format!("replay: prepare IP session: {error}");
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                CliError::runtime(message),
                None,
            );
        }
    };
    let mut session = Session::with_builtins_and_ip(ip_session);
    session.attach_catalog(shared_catalog);
    session.set_label(document.name());
    session.attach_timeline(Arc::clone(&timeline));
    let mut metadata = rhetsim_control::EvidenceMetadata::platform(
        preparation.manifest_digest.clone(),
        preparation.overrides_digest.clone(),
        checker_mode,
        Some(source_kind(source)),
        expected.seed,
        expected.run_time_ns,
        expected.quantum_ns,
        expected.max_reboots,
        built.is_replayable(),
        crate::options_generated::VERSION,
        crate::options_generated::BUILD_COMMIT,
        crate::options_generated::SIMULATOR_PIN,
    );
    // The source kind is a metadata label; keep the original bundle's label so
    // replaying a manifest-scoped bundle through the shared `run` command still
    // reproduces the same canonical evidence and timeline.
    metadata.source = expected.source.clone().or(metadata.source);
    session.set_evidence_metadata(metadata.clone());
    if let Err(error) = session.set_run_dir(run_dir.clone()) {
        let message = format!(
            "replay: create run directory '{}': {error}",
            run_dir.root().display()
        );
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": message}),
            false,
            Some(checker_mode),
            CliError::runtime(message),
            None,
        );
    }
    info!(target: "monitor", "Replay run directory: {}", run_dir.root().display());
    monitor::record_start_and_topology(&mut session, document, &metadata, &built);
    monitor::record_preloaded_ips(&mut session, &preloaded_ips);

    let catalog = crate::catalog().ok();
    let console = monitor::find_console(&built.platform, catalog.as_ref());
    let mut console_log = std::fs::File::create(run_dir.logs_dir().join("console.log")).ok();
    if let Some(console) = &console {
        console.set_console(false);
    }
    session.set_console_available(console.is_some());
    session.set_auto_finalize_evidence(false);
    session.attach_runtime(Box::new(SchedulerRuntime::new(built, &options, 0)));
    if let Err(error) = session.run() {
        let message = format!("replay: simulation failed to start: {error}");
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": message}),
            false,
            Some(checker_mode),
            CliError::runtime(message),
            None,
        );
    }

    let commands = expected.commands.clone();
    let mut command_index = 0;
    while command_index < commands.len() && commands[command_index].step == 0 {
        if let Err(error) = submit_command(&mut session, &commands[command_index]) {
            let message = error.to_string();
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                false,
                Some(checker_mode),
                error,
                None,
            );
        }
        command_index += 1;
    }
    let budget = quantum_ns.clamp(1, monitor::MONITOR_QUANTUM_NS);
    let mut marker_scanner = monitor::MarkerScanner::default();
    for step in 1..=expected.session_steps {
        while command_index < commands.len() && commands[command_index].step == step {
            if let Err(error) = submit_command(&mut session, &commands[command_index]) {
                let message = error.to_string();
                return ReplayRun::failed(
                    json!({"status": "error", "matched": false, "reason": message}),
                    false,
                    Some(checker_mode),
                    error,
                    None,
                );
            }
            command_index += 1;
        }
        if let Err(error) = session.tick(budget) {
            let message = format!("replay: simulation failed: {error}");
            return ReplayRun::failed(
                json!({"status": "error", "matched": false, "reason": message}),
                true,
                Some(checker_mode),
                CliError::runtime(message),
                None,
            );
        }
        let bytes = drain_console_log(console.as_ref(), &mut console_log);
        marker_scanner.feed(&bytes, markers, &mut session);
        if session.state() == SessionState::Destroyed {
            break;
        }
        if let Some(request) = session.take_exit_request() {
            if request.kind == ExitKind::Failure {
                session.set_exit_code(1);
            }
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
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": message}),
            true,
            Some(checker_mode),
            CliError::runtime(message),
            None,
        );
    }
    let bytes = drain_console_log(console.as_ref(), &mut console_log);
    marker_scanner.feed(&bytes, markers, &mut session);
    marker_scanner.flush(markers, &mut session);
    let mut lifecycle_error: Option<String> = None;
    if let Err(error) = session.shutdown() {
        lifecycle_error = Some(format!("replay: shutdown failed: {error}"));
        if session.exit_code() == 0 {
            session.set_exit_code(1);
        }
    }
    if let Err(error) = preparation.finish(Some(&timeline)) {
        let message = error.message().to_string();
        if lifecycle_error.is_none() {
            lifecycle_error = Some(format!("replay: {message}"));
        }
        if session.exit_code() == 0 {
            session.set_exit_code(1);
        }
    }
    if session.checker_failed() {
        session.set_exit_code(1);
    }
    if let Err(error) = session.finalize_evidence() {
        let message = format!("replay: {error}");
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": message}),
            true,
            Some(checker_mode),
            CliError::runtime(message),
            None,
        );
    }
    if let Some(message) = lifecycle_error {
        return ReplayRun::failed(
            json!({"status": "error", "matched": false, "reason": message}),
            true,
            Some(checker_mode),
            CliError::runtime(message),
            None,
        );
    }
    finish_comparison(&expected, &run_dir, checker_mode)
}

/// Print a human-readable replay summary for a completed comparison.
pub fn print_summary(run: &ReplayRun) {
    if let Some(comparison) = &run.comparison {
        if comparison.matched {
            println!(
                "replay: matched ({} canonical events, digest {})",
                comparison.expected_events, comparison.expected_digest
            );
        } else {
            println!("replay: mismatch ({})", comparison.mismatch_message());
        }
    }
}

/// Usage error when replay is requested with an unsupported command shape.
pub fn unsupported_source_error() -> CliError {
    usage_error("--replay requires `run <scenario|manifest>` or a manifest path")
}

/// Keep the skip exit code constant referenced by wrappers.
pub const SKIP_EXIT_CODE: i32 = EXIT_SKIP_PARTIAL;
