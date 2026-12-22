//! Manifest document execution: time budget, run context/summary, and run loop bridge.

use crate::{boot, cli, interactive_enabled, monitor, report, report_checker};
use rhetsim_control::{BuiltPlatform, RunDir, Session};
use rhetsim_core::checker::{CheckerMode, MemChecker};
use rhetsim_core::time::TimelineHandle;
use rhetsim_manifest::ManifestDocument;
use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use tracing::info;

/// Whether the document's boot description boots Linux. Machine-core
/// component classes register their own boot-image classifier; firmware
/// assets are treated as Linux boots for the current platforms.
#[cfg(target_arch = "x86_64")]
fn document_boots_linux(document: &ManifestDocument, manifest_dir: &Path) -> bool {
    let Some(boot) = document.boot() else {
        return false;
    };
    if boot
        .firmware
        .as_deref()
        .is_some_and(|path| !path.is_empty())
    {
        return true;
    }
    if boot.kernel.as_deref().is_none_or(|path| path.is_empty()) {
        return false;
    }
    let Ok(ctx) = rhetsim_realizer::load_boot_context(boot, manifest_dir, 0) else {
        return false;
    };
    let Ok(component_catalog) = crate::composition::catalog::catalog() else {
        return false;
    };
    let class_boots_linux = |kind: &str| {
        component_catalog
            .get(kind)
            .and_then(|class| class.boots_linux)
            .is_some_and(|classify| classify(&ctx))
    };
    match document {
        ManifestDocument::Author(manifest) => manifest
            .units
            .iter()
            .any(|unit| class_boots_linux(&unit.kind)),
        ManifestDocument::Expanded(expanded) => expanded
            .domains
            .iter()
            .flat_map(|domain| domain.units.iter())
            .any(|unit| class_boots_linux(&unit.kind)),
    }
}

/// Whether any unit in the document declares the KVM execution backend.
fn document_uses_kvm_backend(document: &ManifestDocument) -> bool {
    let is_kvm = |backend: rhetsim_core::backend::execution::BackendKind| {
        backend == rhetsim_core::backend::execution::BackendKind::Kvm
    };
    match document {
        ManifestDocument::Author(manifest) => {
            manifest.units.iter().any(|unit| is_kvm(unit.backend))
        }
        ManifestDocument::Expanded(expanded) => expanded
            .domains
            .iter()
            .flat_map(|domain| domain.units.iter())
            .any(|unit| is_kvm(unit.backend)),
    }
}

/// Resolved simulation time budget and quantum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeBudget {
    pub run_time_ns: u64,
    pub quantum_ns: u64,
    pub monitor_time_limit: Option<u64>,
}

/// Mode-default `(run_time_ns, quantum_ns)` for a manifest run.
///
/// KVM platforms get a 10 s host-time budget (flat payloads run in bounded
/// host slices just like bzImage); Linux bzImage manifests also use a 100 ms
/// scheduler quantum.
pub fn default_time_budget(bzimage_manifest: bool, kvm_platform: bool) -> (u64, u64) {
    let run_time_ns = if kvm_platform { 10_000_000_000 } else { 10_000 };
    let quantum_ns = if bzimage_manifest {
        100_000_000
    } else {
        1_000_000
    };
    (run_time_ns, quantum_ns)
}

/// Resolve `--run-time` / `--quantum` (or the seconds-based x86
/// `--boot-timeout`) against scenario defaults and mode defaults.
///
/// `default_run_time` preserves the mode default: 10 µs for generic manifest
/// platforms and 10 s for KVM platforms (including flat x86 payloads).
/// Interactive monitors have no time limit unless the CLI or scenario requests
/// one.
pub fn resolve_time_budget(
    parsed: &crate::cli::args::ParsedArgs,
    default_run_time: u64,
    default_quantum: u64,
    scenario_run: Option<&rhetsim_control::ScenarioRunDefaults>,
    kvm_platform: bool,
) -> Result<TimeBudget, cli::CliError> {
    let explicit_run_time = parsed.opt_num_checked("--run-time")?;
    let explicit_quantum = parsed.opt_num_checked("--quantum")?;
    let explicit_boot_timeout = parsed.opt_num_checked("--boot-timeout")?;
    if explicit_boot_timeout.is_some() && explicit_run_time.is_some() {
        return Err(cli::CliError::usage(
            "--run-time and --boot-timeout cannot be combined",
        ));
    }
    if explicit_boot_timeout.is_some() && !kvm_platform {
        return Err(cli::CliError::usage(
            "--boot-timeout applies only to KVM platform runs",
        ));
    }
    let timeout_run_time = match explicit_boot_timeout {
        Some(seconds) => Some(
            seconds
                .max(1)
                .checked_mul(1_000_000_000)
                .ok_or_else(|| cli::CliError::usage("--boot-timeout is too large"))?,
        ),
        None => None,
    };
    let run_time_ns = explicit_run_time
        .or(timeout_run_time)
        .or_else(|| scenario_run.and_then(|run| run.run_time_ns))
        .unwrap_or(default_run_time);
    let quantum_ns = explicit_quantum
        .or_else(|| scenario_run.and_then(|run| run.quantum_ns))
        .unwrap_or(default_quantum);
    if quantum_ns == 0 {
        return Err(cli::CliError::usage("--quantum must be greater than 0"));
    }
    let has_limit = explicit_run_time.is_some()
        || timeout_run_time.is_some()
        || scenario_run.and_then(|run| run.run_time_ns).is_some();
    Ok(TimeBudget {
        run_time_ns,
        quantum_ns,
        monitor_time_limit: has_limit.then_some(run_time_ns),
    })
}

/// Execution defaults for a run path.
#[derive(Clone, Debug, Default)]
pub struct RunContext {
    /// Non-interactive selection for `rhetsim run` on a non-TTY.
    pub auto_batch: bool,
    /// Enable the user monitor by default for `rhetsim run` on a TTY.
    pub auto_monitor: bool,
    /// Optional scenario metadata and default run options.
    pub scenario: Option<rhetsim_control::ScenarioMeta>,
    /// Cross-model pass state (internal to `--cross-model` runs).
    pub cross_model: Option<crate::cross_model::CrossModelPass>,
}

impl RunContext {
    /// Derive the `rhetsim run` defaults from terminal state and CLI flags.
    pub fn for_run(
        parsed: &crate::cli::args::ParsedArgs,
        is_tty: bool,
        scenario: Option<rhetsim_control::ScenarioMeta>,
    ) -> Self {
        let explicit_monitor = parsed.flag("--monitor") || parsed.flag("--dev-monitor");
        let noninteractive = parsed.flag("--batch") || parsed.flag("-nographic");
        let auto_batch = !is_tty && !explicit_monitor && !noninteractive;
        let auto_monitor = is_tty && !explicit_monitor && !noninteractive;
        Self {
            auto_batch,
            auto_monitor,
            scenario,
            cross_model: None,
        }
    }
}

pub fn source_kind(source: &rhetsim_control::ManifestSource) -> &'static str {
    match source {
        rhetsim_control::ManifestSource::Quick { .. } => "quick",
        rhetsim_control::ManifestSource::File(_) => "manifest",
        rhetsim_control::ManifestSource::Scenario(_) => "scenario",
    }
}

fn checker_kind(mode: CheckerMode) -> &'static str {
    match mode {
        CheckerMode::Off => "off",
        CheckerMode::Warn => "warn",
        CheckerMode::Fail => "fail",
    }
}

/// Metadata describing one completed document run.
#[derive(Clone, Debug, Default)]
pub struct RunSummary {
    /// Manifest/document name.
    pub manifest: String,
    /// Source kind ("quick", "manifest" or "scenario").
    pub source: Option<&'static str>,
    /// Execution route ("platform").
    pub route: Option<&'static str>,
    /// Checker mode name ("off", "warn" or "fail").
    pub checker: Option<&'static str>,
    /// Whether the document actually executed.
    pub executed: bool,
    /// Run time budget in nanoseconds.
    pub run_time_ns: Option<u64>,
    /// Scheduler quantum in nanoseconds.
    pub quantum_ns: Option<u64>,
}

/// Observer notified when a document run finishes.
pub trait RunSummaryObserver {
    /// Called after a run completes or fails at runtime (not for usage/skip).
    fn completed(&mut self, summary: &RunSummary, runtime_error: Option<&str>);
}

thread_local! {
    static RUN_SUMMARY_OBSERVERS: RefCell<Vec<Box<dyn RunSummaryObserver>>> =
        RefCell::new(Vec::new());
}

/// Run `run` with `observer` subscribed to completed document runs on this
/// thread.
pub fn with_run_summary_observer<T>(
    observer: Box<dyn RunSummaryObserver>,
    run: impl FnOnce() -> T,
) -> T {
    RUN_SUMMARY_OBSERVERS.with(|observers| observers.borrow_mut().push(observer));
    let result = run();
    RUN_SUMMARY_OBSERVERS.with(|observers| {
        observers.borrow_mut().pop();
    });
    result
}

fn notify_run_summary(summary: &RunSummary, runtime_error: Option<&str>) {
    RUN_SUMMARY_OBSERVERS.with(|observers| {
        for observer in observers.borrow_mut().iter_mut() {
            observer.completed(summary, runtime_error);
        }
    });
}

struct DocumentRun<'a> {
    document: &'a ManifestDocument,
    manifest_dir: &'a Path,
    source: &'a rhetsim_control::ManifestSource,
    parsed: &'a crate::cli::args::ParsedArgs,
    diag: &'a crate::cli::logging::Options,
    checker_mode: CheckerMode,
}

/// Run a document through the shared frontend.
pub(crate) fn run_document(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &crate::cli::args::ParsedArgs,
    diag: &crate::cli::logging::Options,
    checker_mode: CheckerMode,
    context: RunContext,
) -> Result<(), cli::CliError> {
    let mut summary = RunSummary {
        manifest: document.name().to_string(),
        source: Some(source_kind(source)),
        ..RunSummary::default()
    };
    let result = run_document_inner(
        DocumentRun {
            document,
            manifest_dir,
            source,
            parsed,
            diag,
            checker_mode,
        },
        context,
        &mut summary,
    );
    match &result {
        Ok(()) => notify_run_summary(&summary, None),
        Err(cli::CliError::Runtime(message)) => notify_run_summary(&summary, Some(message)),
        Err(cli::CliError::Usage(_)) | Err(cli::CliError::Skip(_)) => {}
    }
    result
}

fn run_document_inner(
    run: DocumentRun<'_>,
    context: RunContext,
    summary: &mut RunSummary,
) -> Result<(), cli::CliError> {
    let DocumentRun {
        document,
        manifest_dir,
        source,
        parsed,
        diag,
        checker_mode,
    } = run;
    let seed = parsed.num_checked("--seed", 0)?;
    info!(target: "platform", "Platform: {}", document.name());
    match document {
        ManifestDocument::Author(manifest) => {
            info!(target: "platform", "Units:    {}", manifest.units.len());
            info!(target: "platform", "Buses:    {}", manifest.buses.len());
        }
        ManifestDocument::Expanded(expanded) => {
            let units: usize = expanded
                .domains
                .iter()
                .map(|domain| domain.units.len())
                .sum();
            let buses: usize = expanded
                .domains
                .iter()
                .map(|domain| domain.buses.len())
                .sum();
            info!(target: "platform", "Domains:  {}", expanded.domains.len());
            info!(target: "platform", "Units:    {units}");
            info!(target: "platform", "Buses:    {buses}");
        }
    }

    let timeline_output = report::timeline::from_args(parsed)?;
    let mut stdio_monitor = match parsed.str("--monitor") {
        Some(mode) if mode == "stdio" => true,
        Some(mode) => {
            return Err(cli::CliError::usage(format!(
                "unknown --monitor mode '{mode}' (expected stdio)"
            )));
        }
        None => false,
    };
    let dev_monitor = parsed.str("--dev-monitor");
    let qmp_monitor = parsed.str("--qmp");
    let explicit_monitor = stdio_monitor || dev_monitor.is_some() || qmp_monitor.is_some();
    if explicit_monitor && parsed.flag("--batch") {
        return Err(cli::CliError::usage(
            "--monitor/--dev-monitor cannot be combined with --batch",
        ));
    }
    if context.auto_monitor
        && !explicit_monitor
        && !parsed.flag("--batch")
        && !parsed.flag("-nographic")
    {
        stdio_monitor = true;
    }
    let session_mode = stdio_monitor || dev_monitor.is_some() || qmp_monitor.is_some();
    if parsed.flag("--monitor-json") && !stdio_monitor {
        return Err(cli::CliError::usage(
            "--monitor-json requires --monitor stdio",
        ));
    }

    let scenario_run = context.scenario.as_ref().map(|scenario| &scenario.run);
    let max_reboots = if parsed.flag("--max-reboots") {
        parsed.num_checked("--max-reboots", 0)?
    } else {
        scenario_run.and_then(|run| run.max_reboots).unwrap_or(0)
    };
    let boot_interactive = !context.auto_batch && interactive_enabled(parsed);
    let preparation = boot::platform::RunPreparation::new(
        document,
        manifest_dir,
        parsed,
        diag,
        boot::platform::BootPreparationOptions {
            interactive: boot_interactive,
            session_mode,
            max_reboots,
        },
        context
            .cross_model
            .as_ref()
            .map(|pass| Arc::clone(&pass.recorder)),
    )?;
    let document = &preparation.document;
    let manifest_dir = preparation.manifest_dir.as_path();
    summary.route = Some("platform");
    summary.checker = Some(checker_kind(checker_mode));

    // Host-driven KVM runs (bzImage, firmware and flat payloads alike) need
    // seconds of guest/host time, unlike deterministic micro-benchmarks.
    #[cfg(target_arch = "x86_64")]
    let bzimage_manifest = document_boots_linux(document, manifest_dir);
    #[cfg(not(target_arch = "x86_64"))]
    let bzimage_manifest = false;
    let kvm_platform = document_uses_kvm_backend(document);
    let (default_run_time, default_quantum) = default_time_budget(bzimage_manifest, kvm_platform);
    let budget = resolve_time_budget(
        parsed,
        default_run_time,
        default_quantum,
        scenario_run,
        kvm_platform,
    )?;
    summary.run_time_ns = Some(budget.run_time_ns);
    summary.quantum_ns = Some(budget.quantum_ns);
    // Interactive sessions and runs bounded by an explicit time budget use
    // the run budget as the free-running stop condition; non-interactive
    // batch runs without an explicit time budget keep the built-in guard.
    let unbounded_free_running = session_mode || budget.monitor_time_limit.is_some();
    let batch_evidence = !session_mode && context.cross_model.is_none();
    let timeline: Option<TimelineHandle> = if session_mode {
        timeline_output
            .as_ref()
            .map(|output| Arc::clone(&output.handle))
    } else if batch_evidence {
        Some(
            timeline_output
                .as_ref()
                .map(|output| Arc::clone(&output.handle))
                .unwrap_or_else(|| rhetsim_core::time::Timeline::handle(seed)),
        )
    } else {
        timeline_output
            .as_ref()
            .map(|output| Arc::clone(&output.handle))
    };
    let options = rhetsim_control::execute::RunOptions {
        run_time_ns: budget.run_time_ns,
        quantum_ns: budget.quantum_ns,
        steps: preparation.boot_steps(),
        free_running_max_steps: unbounded_free_running.then_some(u64::MAX),
        max_reboots,
        checker_mode,
        timeline: timeline.clone(),
    };
    if session_mode {
        match monitor::run(monitor::MonitorRequest {
            preparation: &preparation,
            parsed,
            checker_mode,
            options: &options,
            stdio: stdio_monitor,
            dev_monitor: dev_monitor.as_deref(),
            qmp_socket: qmp_monitor.as_deref(),
            time_limit: budget.monitor_time_limit,
            seed,
            source: Some(source_kind(source)),
            markers: context
                .scenario
                .as_ref()
                .map(|scenario| scenario.markers.as_slice())
                .unwrap_or(&[]),
        }) {
            Ok(executed) => {
                summary.executed = executed;
                if executed {
                    if let Some(output) = &timeline_output {
                        report::timeline::finish(output);
                    }
                }
            }
            Err(error) => {
                if let Some(output) = &timeline_output {
                    report::timeline::finish(output);
                }
                return Err(cli::CliError::runtime(error));
            }
        }
        return Ok(());
    }
    let mut on_checker = |checker: Option<&Arc<MemChecker>>| report_checker(checker);
    let result = execute_batch(&preparation, &options, &mut on_checker);
    let run_dir = if batch_evidence {
        Some(batch_run_dir(document, parsed))
    } else {
        None
    };
    match result {
        Ok(report) => {
            summary.executed = report.executed;
            if let Some(pass) = &context.cross_model {
                let catalog = crate::catalog().map_err(cli::CliError::runtime)?;
                crate::cross_model::record_pass(pass, &report.built, &catalog);
            }
            let finish_result = preparation.finish(timeline.as_ref());
            let checker_bundle = report.built.checker_bundle();
            let checker_failed = checker_bundle.failed();
            let exit_code = i32::from(checker_failed || finish_result.is_err());
            let evidence_result = match &run_dir {
                Some(run_dir) if batch_evidence => finalize_batch_evidence(
                    document,
                    source,
                    parsed,
                    None,
                    checker_mode,
                    timeline.as_ref(),
                    run_dir,
                    Some(&report.built),
                    seed,
                    max_reboots,
                    budget.run_time_ns,
                    budget.quantum_ns,
                    preparation.steps_total().max(report.steps),
                    report.simulated_ns,
                    exit_code,
                    true,
                ),
                _ => Ok(()),
            };
            if report.executed {
                if let Some(output) = &timeline_output {
                    report::timeline::finish(output);
                }
            }
            finish_result?;
            evidence_result?;
            if checker_failed {
                return Err(cli::CliError::runtime(format!(
                    "checker failed: {} violation(s) in {} mode",
                    checker_bundle.total(),
                    checker_bundle.mode_name()
                )));
            }
            Ok(())
        }
        Err(rhetsim_control::execute::ExecuteError::Build(error)) => {
            record_partial_batch_evidence(
                document,
                source,
                parsed,
                checker_mode,
                timeline.as_ref(),
                run_dir.as_ref(),
                seed,
                max_reboots,
                budget.run_time_ns,
                budget.quantum_ns,
            );
            Err(cli::CliError::runtime(error))
        }
        Err(rhetsim_control::execute::ExecuteError::StartScope(error)) => {
            record_partial_batch_evidence(
                document,
                source,
                parsed,
                checker_mode,
                timeline.as_ref(),
                run_dir.as_ref(),
                seed,
                max_reboots,
                budget.run_time_ns,
                budget.quantum_ns,
            );
            Err(cli::CliError::runtime(error))
        }
        Err(rhetsim_control::execute::ExecuteError::Run(error)) => {
            record_partial_batch_evidence(
                document,
                source,
                parsed,
                checker_mode,
                timeline.as_ref(),
                run_dir.as_ref(),
                seed,
                max_reboots,
                budget.run_time_ns,
                budget.quantum_ns,
            );
            if let Some(output) = &timeline_output {
                report::timeline::finish(output);
            }
            Err(cli::CliError::runtime(format!("Simulation error: {error}")))
        }
        Err(rhetsim_control::execute::ExecuteError::InvalidInput(error)) => {
            Err(cli::CliError::usage(error))
        }
        Err(rhetsim_control::execute::ExecuteError::Boot(error)) => {
            record_partial_batch_evidence(
                document,
                source,
                parsed,
                checker_mode,
                timeline.as_ref(),
                run_dir.as_ref(),
                seed,
                max_reboots,
                budget.run_time_ns,
                budget.quantum_ns,
            );
            Err(cli::CliError::runtime(error))
        }
    }
}

fn execute_batch(
    preparation: &boot::platform::RunPreparation,
    options: &rhetsim_control::execute::RunOptions,
    on_checker: &mut dyn FnMut(Option<&Arc<MemChecker>>),
) -> Result<rhetsim_control::execute::ExecuteReport, rhetsim_control::execute::ExecuteError> {
    let build = |checker_mode, timeline| preparation.build_platform(checker_mode, timeline);
    rhetsim_control::execute::execute(options, build, on_checker)
}

fn batch_run_dir(document: &ManifestDocument, parsed: &crate::cli::args::ParsedArgs) -> RunDir {
    match parsed.str("--run-dir") {
        Some(path) => RunDir::new(path),
        None => RunDir::for_session(&format!("{}-{}", document.name(), std::process::id())),
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_batch_evidence(
    document: &ManifestDocument,
    source: &rhetsim_control::ManifestSource,
    _parsed: &crate::cli::args::ParsedArgs,
    source_override: Option<&str>,
    checker_mode: CheckerMode,
    timeline: Option<&TimelineHandle>,
    run_dir: &RunDir,
    built: Option<&BuiltPlatform>,
    seed: u64,
    max_reboots: u64,
    run_time_ns: u64,
    quantum_ns: u64,
    steps: u64,
    simulated_ns: u64,
    exit_code: i32,
    complete: bool,
) -> Result<(), cli::CliError> {
    let metadata = match built {
        Some(built) => monitor::evidence_metadata(
            document,
            built,
            checker_mode,
            source_override.or(Some(source_kind(source))),
            seed,
            Some(run_time_ns),
            Some(quantum_ns),
            max_reboots,
        ),
        None => monitor::evidence_metadata_with_replayable(
            document,
            checker_mode,
            source_override.or(Some(source_kind(source))),
            seed,
            Some(run_time_ns),
            Some(quantum_ns),
            max_reboots,
            false,
        ),
    };
    let (ip_session, preloaded_ips) = monitor::prepare_ip_session().map_err(|error| {
        cli::CliError::runtime(format!("prepare IP session for batch evidence: {error}"))
    })?;
    let mut session = Session::with_builtins_and_ip(ip_session);
    session.set_label(document.name());
    if let Some(timeline) = timeline {
        session.attach_timeline(Arc::clone(timeline));
    }
    session.set_evidence_metadata(metadata.clone());
    session.set_run_dir(run_dir.clone()).map_err(|error| {
        cli::CliError::runtime(format!(
            "create run directory '{}': {error}",
            run_dir.root().display()
        ))
    })?;
    session.set_auto_finalize_evidence(false);
    if let Some(built) = built {
        session.attach_catalog(built.catalog.clone());
        session.set_evidence_snapshots(Some(built.metrics_bundle()), Some(built.checker_bundle()));
        if let Some((initial, current, history)) = built.slot_evidence() {
            session.set_slot_evidence(initial, current, history);
        }
        monitor::record_start_and_topology(&mut session, document, &metadata, built);
        monitor::record_preloaded_ips(&mut session, &preloaded_ips);
        session.record_event_correlated("session.mode", "run", "mode=batch");
    }
    session.run().map_err(cli::CliError::runtime)?;
    session.set_evidence_progress(steps, Some(simulated_ns));
    session.set_exit_code(exit_code);
    session.shutdown().map_err(cli::CliError::runtime)?;
    let result = if complete {
        session.finalize_evidence()
    } else {
        session.finalize_partial_evidence()
    };
    result.map(|_| ()).map_err(cli::CliError::runtime)
}

/// Re-execute a deterministic batch run for `--replay` using the recorded
/// budget/seed and write its evidence bundle to `run_dir`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn replay_batch_run(
    preparation: &boot::platform::RunPreparation,
    source: &rhetsim_control::ManifestSource,
    parsed: &crate::cli::args::ParsedArgs,
    source_override: Option<&str>,
    checker_mode: CheckerMode,
    seed: u64,
    max_reboots: u64,
    run_time_ns: u64,
    quantum_ns: u64,
    run_dir: &RunDir,
) -> Result<(), cli::CliError> {
    let document = &preparation.document;
    let timeline = rhetsim_core::time::Timeline::handle(seed);
    let options = rhetsim_control::execute::RunOptions {
        run_time_ns,
        quantum_ns,
        steps: preparation.boot_steps(),
        free_running_max_steps: None,
        max_reboots,
        checker_mode,
        timeline: Some(timeline.clone()),
    };
    let mut on_checker = |checker: Option<&Arc<MemChecker>>| report_checker(checker);
    let report = match execute_batch(preparation, &options, &mut on_checker) {
        Ok(report) => report,
        Err(rhetsim_control::execute::ExecuteError::Build(error))
        | Err(rhetsim_control::execute::ExecuteError::StartScope(error))
        | Err(rhetsim_control::execute::ExecuteError::Boot(error)) => {
            return Err(cli::CliError::runtime(error))
        }
        Err(rhetsim_control::execute::ExecuteError::Run(error)) => {
            return Err(cli::CliError::runtime(error))
        }
        Err(rhetsim_control::execute::ExecuteError::InvalidInput(error)) => {
            return Err(cli::CliError::usage(error))
        }
    };
    let finish_result = preparation.finish(Some(&timeline));
    let checker_bundle = report.built.checker_bundle();
    let checker_failed = checker_bundle.failed();
    let exit_code = i32::from(checker_failed || finish_result.is_err());
    finalize_batch_evidence(
        document,
        source,
        parsed,
        source_override,
        checker_mode,
        Some(&timeline),
        run_dir,
        Some(&report.built),
        seed,
        max_reboots,
        run_time_ns,
        quantum_ns,
        preparation.steps_total().max(report.steps),
        report.simulated_ns,
        exit_code,
        true,
    )?;
    finish_result?;
    if checker_failed {
        return Err(cli::CliError::runtime(format!(
            "checker failed: {} violation(s) in {} mode",
            checker_bundle.total(),
            checker_bundle.mode_name()
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_partial_batch_evidence(
    document: &ManifestDocument,
    source: &rhetsim_control::ManifestSource,
    parsed: &crate::cli::args::ParsedArgs,
    checker_mode: CheckerMode,
    timeline: Option<&TimelineHandle>,
    run_dir: Option<&RunDir>,
    seed: u64,
    max_reboots: u64,
    run_time_ns: u64,
    quantum_ns: u64,
) {
    let Some(run_dir) = run_dir else {
        return;
    };
    if let Err(error) = finalize_batch_evidence(
        document,
        source,
        parsed,
        None,
        checker_mode,
        timeline,
        run_dir,
        None,
        seed,
        max_reboots,
        run_time_ns,
        quantum_ns,
        0,
        0,
        1,
        false,
    ) {
        tracing::warn!(target: "evidence", "failed to write partial batch evidence: {error}");
    }
}
