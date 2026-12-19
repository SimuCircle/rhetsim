//! `--cross-model` multi-pass runner (A2 runtime wiring).
//!
//! One pass per fidelity level declared by the manifest's multi-fidelity
//! components: the same workload runs once per level, each pass collects
//! per-unit [`CrossModelObservation`]s from realized platform state, and the
//! shared A2 rules compare each unit across passes within the unit's own
//! execution-mode contract. Violations merge into the checker bundle written
//! as `checker.json` under `./rhetsim-runs/<name>-cross-model/`, together with
//! per-pass metrics snapshots; evidence is written in Warn and Fail modes.

use crate::cli::args::ParsedArgs;
use crate::cli::{self, CliError};
use crate::{run_document, RunContext};
use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::checker::{Checker, CheckerMode, Violation};
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::conformance::CrossModelObservation;
use rhetsim_manifest::{ExpandedManifest, FidelityRequest, ManifestDocument};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Per-pass state threaded through one `run_document` call.
#[derive(Clone, Debug)]
pub struct CrossModelPass {
    pub(crate) recorder: Arc<rhetsim_control::CanonicalEventRecorder>,
    pub(crate) fidelity: FidelityLevel,
    pub(crate) forced_nondeterministic: bool,
    pub(crate) observations: Arc<Mutex<Vec<CrossModelObservation>>>,
    pub(crate) pass_index: usize,
    pub(crate) mem_violations: Arc<Mutex<Vec<Violation>>>,
    pub(crate) metrics: Arc<Mutex<Vec<rhetsim_control::CrossModelPassEvidence>>>,
}

/// Unit kinds used by the expanded document whose class declares multiple
/// fidelities. The document must already include composite expansion so
/// multi-fidelity child-domain units are discovered.
fn multi_fidelity_kinds(
    expanded: &ExpandedManifest,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Vec<String> {
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    for domain in &expanded.domains {
        for unit in &domain.units {
            kinds.insert(unit.kind.clone());
        }
    }
    for template in &expanded.slot_templates {
        kinds.insert(template.kind.clone());
    }
    kinds
        .into_iter()
        .filter(|kind| {
            catalog
                .get(kind)
                .is_some_and(|class| class.fidelities.len() > 1)
        })
        .collect()
}

/// The explicit fidelity request selecting one concrete level.
fn fidelity_request(level: FidelityLevel) -> FidelityRequest {
    match level {
        FidelityLevel::Functional => FidelityRequest::Functional,
        FidelityLevel::Analytical => FidelityRequest::Analytical,
        FidelityLevel::Loose => FidelityRequest::Loose,
        FidelityLevel::Approximate => FidelityRequest::Approximate,
        FidelityLevel::CycleAccurate => FidelityRequest::CycleAccurate,
    }
}

/// Collect the observations produced by one pass of `run_document`.
pub(crate) fn record_pass(
    pass: &CrossModelPass,
    built: &rhetsim_control::BuiltPlatform,
    catalog: &rhetsim_kit::ComponentCatalog,
) {
    let deterministic = !pass.forced_nondeterministic && built.is_replayable();
    let observations = rhetsim_control::collect_cross_model_observations(
        &built.platform,
        catalog,
        pass.fidelity,
        deterministic,
        &pass.recorder,
    );
    pass.observations.lock_or_recover().extend(observations);
    pass.mem_violations
        .lock_or_recover()
        .extend(rhetsim_control::built_mem_violations(built));
    pass.metrics
        .lock_or_recover()
        .push(rhetsim_control::CrossModelPassEvidence {
            pass_index: pass.pass_index,
            fidelity: pass.fidelity,
            metrics: rhetsim_control::built_metrics_bundle(built),
        });
}

fn push_unique_violations(target: &mut Vec<Violation>, source: Vec<Violation>) {
    for violation in source {
        if !target.contains(&violation) {
            target.push(violation);
        }
    }
}

/// Run the multi-pass cross-model comparison for one document.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &ParsedArgs,
    diag: &cli::logging::Options,
    checker_mode: CheckerMode,
    context: RunContext,
) -> Result<(), CliError> {
    if checker_mode == CheckerMode::Off {
        return Err(crate::cli::usage_error(
            "--cross-model requires --checker warn or --checker fail",
        ));
    }
    if parsed.flag("--monitor") || parsed.flag("--dev-monitor") || parsed.flag("--qmp") {
        return Err(crate::cli::usage_error(
            "--cross-model cannot be combined with --monitor/--dev-monitor/--qmp",
        ));
    }
    if parsed.str("--fidelity").is_some()
        || parsed.str("--fidelity-for").is_some()
        || parsed.str("--kpu-model").is_some()
        || parsed.str("--ai2d-model").is_some()
    {
        return Err(crate::cli::usage_error(
            "--cross-model cannot be combined with --fidelity/--fidelity-for/--kpu-model/--ai2d-model",
        ));
    }
    let catalog = crate::catalog().map_err(crate::cli::runtime_error)?;
    // Normalize to the fully expanded document (including component
    // companions and composite child domains) so discovery and per-pass
    // fidelity overrides cover every realized unit kind.
    let expanded = document
        .to_expanded_with_catalog(&catalog)
        .map_err(|error| crate::cli::runtime_error(format!("expand manifest: {error}")))?;
    let kinds = multi_fidelity_kinds(&expanded, &catalog);
    if kinds.is_empty() {
        return Err(crate::cli::usage_error(
            "--cross-model requires at least one unit whose class declares multiple fidelity levels",
        ));
    }
    // One pass per distinct declared level (a kind only participates in the
    // passes whose level it declares).
    let levels: BTreeSet<FidelityLevel> = kinds
        .iter()
        .filter_map(|kind| catalog.get(kind))
        .flat_map(|class| class.fidelities.iter().copied())
        .collect();
    if levels.len() < 2 {
        return Err(crate::cli::usage_error(
            "--cross-model requires at least two distinct fidelity levels across the multi-fidelity units",
        ));
    }
    let forced_nondeterministic = crate::mttcg::config_from_args(parsed)
        .map_err(crate::cli::usage_error)?
        .enabled;

    let observations = Arc::new(Mutex::new(Vec::new()));
    let mem_violations = Arc::new(Mutex::new(Vec::new()));
    let metrics = Arc::new(Mutex::new(Vec::new()));
    for (index, level) in levels.iter().enumerate() {
        let mut pass_document = ManifestDocument::Expanded(expanded.clone());
        let pairs: Vec<(String, FidelityRequest)> = kinds
            .iter()
            .filter(|kind| {
                catalog
                    .get(kind)
                    .is_some_and(|class| class.fidelities.contains(level))
            })
            .map(|kind| (kind.clone(), fidelity_request(*level)))
            .collect();
        crate::apply_fidelity_for(&mut pass_document, &pairs);
        let pass = CrossModelPass {
            recorder: Arc::new(rhetsim_control::CanonicalEventRecorder::new()),
            fidelity: *level,
            forced_nondeterministic,
            observations: Arc::clone(&observations),
            pass_index: index,
            mem_violations: Arc::clone(&mem_violations),
            metrics: Arc::clone(&metrics),
        };
        let mut pass_context = context.clone();
        pass_context.auto_monitor = false;
        pass_context.cross_model = Some(pass);
        info!(
            target: "cross-model",
            "pass {}/{}: fidelity={}",
            index + 1,
            levels.len(),
            level.name()
        );
        run_document(
            &pass_document,
            manifest_dir,
            source,
            parsed,
            diag,
            checker_mode,
            pass_context,
        )?;
    }

    let observations = observations.lock_or_recover().clone();
    let checker = rhetsim_control::CrossModelChecker::new(checker_mode);
    // In Fail mode `check` records every violation and returns the first as an
    // error; evidence must still be written before the command exits.
    let check_result = checker.check(&observations);
    let cross_violations = checker.violations();
    let mut memory_violations = Vec::new();
    push_unique_violations(
        &mut memory_violations,
        mem_violations.lock_or_recover().clone(),
    );
    let memory_count = memory_violations.len();
    let mut combined = memory_violations;
    combined.extend(cross_violations.clone());
    let summary = rhetsim_control::cross_model_summary(&observations);
    let bundle = rhetsim_control::CheckerBundle::from_violations_with_cross_model(
        checker_mode,
        combined,
        Some(summary),
    );
    let pass_evidence = metrics.lock_or_recover().clone();
    let root =
        rhetsim_control::run_dir::RunDir::for_session(&format!("{}-cross-model", expanded.name));
    let evidence_dir =
        rhetsim_control::write_cross_model_evidence(root.root(), &bundle, &pass_evidence)
            .map_err(crate::cli::runtime_error)?;
    info!(
        target: "cross-model",
        "compared {} unit observations across {} passes; violations: {}",
        observations.len(),
        levels.len(),
        cross_violations.len()
    );
    for violation in &cross_violations {
        warn!(
            target: "cross-model",
            "[{}] {}",
            violation.rule,
            violation.detail
        );
    }
    info!(
        target: "cross-model",
        "evidence written to {} (checker.json includes the cross_model summary)",
        evidence_dir.display()
    );
    if !bundle.passed() {
        return Err(crate::cli::runtime_error(format!(
            "cross-model checker failed with {} violation(s) ({} cross-model, {} memory)",
            bundle.total(),
            cross_violations.len(),
            memory_count
        )));
    }
    check_result.map_err(|error| crate::cli::runtime_error(error.to_string()))?;
    Ok(())
}
