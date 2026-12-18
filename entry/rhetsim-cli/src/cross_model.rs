//! `--cross-model` multi-pass runner (A2 runtime wiring).
//!
//! One pass per fidelity level declared by the manifest's multi-fidelity
//! components: the same workload runs once per level, each pass collects a
//! [`CrossModelObservation`] from realized platform state, and the shared A2
//! rules compare all observations afterwards. Violations merge into the
//! checker bundle written as `checker.json` (with the `cross_model` summary
//! section) under `./rhetsim-runs/<name>-cross-model/`.

use crate::cli::args::ParsedArgs;
use crate::cli::{self, CliError};
use crate::{run_document, RunContext};
use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::checker::{Checker, CheckerMode, Violation};
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::conformance::CrossModelObservation;
use rhetsim_manifest::{FidelityRequest, ManifestDocument};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Per-pass state threaded through one `run_document` call.
#[derive(Clone, Debug)]
pub(crate) struct CrossModelPass {
    pub(crate) recorder: Arc<rhetsim_control::CanonicalEventRecorder>,
    pub(crate) fidelity: FidelityLevel,
    pub(crate) observations: Arc<Mutex<Vec<CrossModelObservation>>>,
    pub(crate) pass_index: usize,
    pub(crate) mem_violations: Arc<Mutex<Vec<Violation>>>,
    pub(crate) metrics: Arc<Mutex<Option<rhetsim_control::MetricsBundle>>>,
}

/// Unit kinds used by the document whose class declares multiple fidelities.
fn multi_fidelity_kinds(
    document: &ManifestDocument,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Vec<String> {
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    match document {
        ManifestDocument::Author(manifest) => {
            for unit in manifest.units.iter().chain(manifest.templates.iter()) {
                kinds.insert(unit.kind.clone());
            }
        }
        ManifestDocument::Expanded(expanded) => {
            for domain in &expanded.domains {
                for unit in &domain.units {
                    kinds.insert(unit.kind.clone());
                }
            }
            for template in &expanded.slot_templates {
                kinds.insert(template.kind.clone());
            }
        }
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

/// Collect the observation produced by one pass of `run_document`.
pub(crate) fn record_pass(
    pass: &CrossModelPass,
    built: &rhetsim_control::BuiltPlatform,
    catalog: &rhetsim_kit::ComponentCatalog,
) {
    let observation = rhetsim_control::collect_cross_model_observation(
        &built.platform,
        catalog,
        pass.fidelity,
        &pass.recorder,
    );
    pass.observations.lock_or_recover().push(observation);
    if pass.pass_index == 0 {
        *pass.mem_violations.lock_or_recover() = rhetsim_control::built_mem_violations(built);
        *pass.metrics.lock_or_recover() = Some(rhetsim_control::built_metrics_bundle(built));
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
    binary: cli::Binary,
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
    if binary == cli::Binary::Test {
        return Err(crate::cli::usage_error(
            "--cross-model is not available for the test binary",
        ));
    }

    let catalog = crate::catalog().map_err(crate::cli::runtime_error)?;
    let kinds = multi_fidelity_kinds(document, &catalog);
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

    let observations = Arc::new(Mutex::new(Vec::new()));
    let mem_violations = Arc::new(Mutex::new(Vec::new()));
    let metrics = Arc::new(Mutex::new(None));
    for (index, level) in levels.iter().enumerate() {
        let mut pass_document = document.clone();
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
            binary,
        )?;
    }

    let observations = observations.lock_or_recover().clone();
    let checker = rhetsim_control::CrossModelChecker::new(checker_mode);
    // In Fail mode the first violation aborts with a non-zero exit; in Warn
    // mode violations are recorded and reported below.
    checker
        .check(&observations)
        .map_err(|error| crate::cli::runtime_error(error.to_string()))?;
    let cross_violations = checker.violations();
    let mut combined = mem_violations.lock_or_recover().clone();
    combined.extend(cross_violations.clone());
    let bundle = rhetsim_control::CheckerBundle::from_violations_with_cross_model(
        checker_mode,
        combined,
        Some(rhetsim_control::cross_model_summary(&observations)),
    );
    let metrics_bundle = metrics
        .lock_or_recover()
        .clone()
        .unwrap_or_else(rhetsim_control::MetricsBundle::empty);
    let root =
        rhetsim_control::run_dir::RunDir::for_session(&format!("{}-cross-model", document.name()));
    let evidence_dir =
        rhetsim_control::write_cross_model_evidence(root.root(), &bundle, &metrics_bundle)
            .map_err(crate::cli::runtime_error)?;
    info!(
        target: "cross-model",
        "compared {} model passes through {}; violations: {}",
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
            "cross-model checker failed with {} violation(s)",
            cross_violations.len()
        )));
    }
    Ok(())
}
