//! Deterministic replay v1 report adapter for the test frontend.
//!
//! The replay driver itself lives in `rhetsim-cli` so the main CLI and the
//! test frontend share the same lifecycle, command-argument replay and
//! artifact verification behavior. This module only writes the deterministic
//! test report and prints the replay summary.

use crate::report::{ReportContext, ReportPaths};
use rhetsim_cli::cli::args::ParsedArgs;
use rhetsim_cli::cli::CliError;
use rhetsim_cli::{monitor, source_kind};
use rhetsim_control::replay::ReplayEvidence;
use rhetsim_core::checker::CheckerMode;
use rhetsim_manifest::ManifestDocument;
use serde_json::Value;
use std::path::Path;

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

pub(crate) fn run(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &ParsedArgs,
    diag: &rhetsim_cli::cli::logging::Options,
    evidence_path: &Path,
    markers: &[String],
) -> Result<(), CliError> {
    let report_paths = ReportPaths::from_args(parsed)?;
    let expected = ReplayEvidence::load(evidence_path).ok();
    let run = rhetsim_cli::replay::run(
        document,
        manifest_dir,
        source,
        parsed,
        diag,
        evidence_path,
        markers,
    );
    write_replay_report(
        &report_paths,
        document,
        source,
        run.checker_mode,
        expected.as_ref(),
        ReplayOutcome {
            replay: run.replay.clone(),
            executed: run.executed,
            passed: run.passed,
            exit_code: run.exit_code,
        },
    )?;
    rhetsim_cli::replay::print_summary(&run);
    run.result
}
