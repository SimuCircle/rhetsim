//! rhetsim — load manifest, instantiate platform, run simulation

mod authoring;
pub mod boot;
pub mod cli;
mod completion;
pub mod composition;
pub(crate) mod cross_model;
mod dev_monitor;
pub mod frontend;
pub mod inspect;
mod ip;
pub use boot::plan::boot_plan;
pub use composition::catalog::catalog;
pub(crate) use report::listing::{
    print_boot_plan, print_boundaries, print_domains, print_power, print_scopes,
};
pub mod monitor;
mod mttcg;
pub mod options_generated {
    include!(concat!(env!("OUT_DIR"), "/options_generated.rs"));
}
pub mod profiles;
mod qmp_monitor;
pub mod quick;
pub mod report;
mod subcommands;
#[cfg(target_arch = "x86_64")]
use cli::args::ParsedArgs;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::error::OmniResult;
use rhetsim_kit::ExecutionBinding;

use rhetsim_core::host::{ConsoleIo, HostMemory};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::Unit;
use rhetsim_manifest::manifest::Manifest;
use rhetsim_manifest::{FidelityRequest, ManifestDocument};
use std::cell::RefCell;
use std::io::{Read as IoRead, Write as IoWrite};
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Batch idle jumps at most this much virtual time per iteration.
pub(crate) use rhetsim_control::FREE_RUNNING_IDLE_BATCH_JUMP as IDLE_BATCH_JUMP;
/// Timer deadlines further out than one hour are treated as "no timer".
pub(crate) use rhetsim_control::FREE_RUNNING_IDLE_HORIZON_TICKS as IDLE_HORIZON_TICKS;
/// CLINT timebase of the reference platforms (DTB `timebase-frequency`).
pub(crate) use rhetsim_control::FREE_RUNNING_TIMEBASE_HZ as TIMEBASE_HZ;

/// Convert CLINT mtime ticks to simulated nanoseconds.
pub(crate) fn clint_ticks_to_ns(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000_000_000 / TIMEBASE_HZ)
}
/// Marker printed by the initramfs /init.
pub(crate) const INIT_OK_MARKER: &[u8] = b"RHETSIM_INIT_OK";
use tracing::{error, info, warn};

fn print_help(include_dev: bool, topic: Option<&str>) -> Result<(), cli::CliError> {
    match options_generated::help_text(include_dev, topic) {
        Ok(text) => {
            print!("{text}");
            Ok(())
        }
        Err(error) => Err(cli::usage_error(error)),
    }
}

/// Topic argument for `--help <topic>` / `--help-all <topic>` when it directly
/// follows the help flag.
fn help_topic(args: &[String]) -> Option<&str> {
    let first = args.get(1).map(String::as_str);
    if !matches!(first, Some("--help" | "-h" | "--help-all")) {
        return None;
    }
    match args.get(2) {
        Some(topic) if !topic.starts_with('-') => Some(topic.as_str()),
        _ => None,
    }
}

/// `-nographic` keeps its historical RhetSim meaning: non-interactive UART
/// output (same behavior as `--batch`); it does not enable input.
pub fn interactive_enabled(parsed: &crate::cli::args::ParsedArgs) -> bool {
    !parsed.flag("--batch") && !parsed.flag("-nographic")
}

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

/// Run the rhetsim CLI frontend with the process arguments.
pub fn run_cli() {
    run_cli_for(std::env::args().collect());
}

/// Run the CLI frontend with explicit arguments including argv[0].
///
/// Used by fixture frontends that register extra component classes before
/// entering the standard CLI flow.
#[doc(hidden)]
pub fn run_cli_with_args(args: Vec<String>) {
    run_cli_for(args);
}

/// Register an extra component class for this process (fixture/test hook).
#[doc(hidden)]
pub fn register_extra_component_class(class: rhetsim_kit::ComponentClass) -> Result<(), String> {
    crate::composition::catalog::register_extra_class(class)
}

/// Print a CLI error in the unified `program: kind: message` or JSON form.
pub fn report_cli_error(error: &cli::CliError, program: &str, error_json: bool) {
    if error_json {
        let kind = match error {
            cli::CliError::Usage(_) => "usage",
            cli::CliError::Runtime(_) => "runtime",
            cli::CliError::Skip(_) => "skip",
        };
        let payload = serde_json::json!({
            "error": {
                "binary": program,
                "kind": kind,
                "exit_code": error.exit_code(),
                "message": error.message(),
            },
        });
        match serde_json::to_string(&payload) {
            Ok(text) => eprintln!("{text}"),
            Err(_) => eprintln!(
                "{{\"error\":{{\"binary\":\"{}\",\"kind\":\"{}\",\"exit_code\":{},\"message\":\"{}\"}}}}",
                program,
                kind,
                error.exit_code(),
                error.message().replace('\\', "\\\\").replace('"', "\\\"")
            ),
        }
    } else if !error.message().is_empty() {
        let prefix = match error {
            cli::CliError::Skip(_) => "skipped",
            cli::CliError::Usage(_) | cli::CliError::Runtime(_) => "error",
        };
        eprintln!("{program}: {prefix}: {}", error.message());
    }
}

/// Whether raw argv requests `--error-json` error output.
pub fn raw_args_request_error_json(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--error-json" || arg.starts_with("--error-json="))
}

fn run_cli_for(args: Vec<String>) {
    let raw_args: Vec<String> = args.iter().skip(1).cloned().collect();
    let error_json = raw_args_request_error_json(&raw_args);
    if let Err(error) = run_cli_inner(&args) {
        report_cli_error(&error, "rhetsim", error_json);
        std::process::exit(error.exit_code());
    }
}

fn run_cli_inner(args: &[String]) -> Result<(), cli::CliError> {
    if args.len() < 2 {
        options_generated::print_usage();
        return Err(cli::CliError::usage(""));
    }

    let parsed = ParsedArgs::parse(args).map_err(cli::usage_error)?;

    if parsed.flag("--help") || parsed.flag("--help-all") {
        let include_dev = parsed.flag("--help-all");
        let topic = help_topic(args);
        if topic.is_some() && args.len() > 3 {
            return Err(cli::usage_error("help accepts at most one topic"));
        }
        return print_help(include_dev, topic);
    }
    if parsed.flag("--version") {
        print!("{}", options_generated::version_text());
        return Ok(());
    }
    composition::plugins::init_from_args(&parsed)?;
    let diag = cli::logging::init(args)?;
    dispatch(&parsed, &diag)
}

/// Dispatch an already parsed command line to the matching subcommand or
/// simulation mode.
pub fn dispatch(parsed: &ParsedArgs, diag: &cli::logging::Options) -> Result<(), cli::CliError> {
    if parsed.flag("--list-machines") {
        return frontend::list_machines(parsed);
    }
    if parsed.flag("--list-units") {
        return frontend::list_units(parsed);
    }
    if parsed.flag("--print-models") {
        return frontend::print_models(parsed);
    }
    if parsed.flag("--list-observability") {
        return frontend::list_observability(parsed);
    }

    match parsed.positionals().first().map(String::as_str) {
        Some("run") => return frontend::run_command(parsed, diag),
        Some("inspect") => return subcommands::inspect_command(parsed),
        Some("validate") => return subcommands::validate_command(parsed),
        Some("evidence") => return subcommands::evidence_command(parsed),
        Some("completion") => return subcommands::completion_command(parsed),
        Some("component") => return authoring::component_command(parsed),
        Some("conformance") => return authoring::conformance_command(parsed),
        Some("ip") => return ip::ip_command(parsed),
        _ => {}
    }
    if parsed.is_quick_mode() {
        return quick::run(parsed, diag);
    }
    frontend::run_manifest_mode(parsed, diag)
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
        document,
        manifest_dir,
        source,
        parsed,
        diag,
        checker_mode,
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

#[allow(clippy::too_many_arguments)]
fn run_document_inner(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &crate::cli::args::ParsedArgs,
    diag: &crate::cli::logging::Options,
    checker_mode: CheckerMode,
    context: RunContext,
    summary: &mut RunSummary,
) -> Result<(), cli::CliError> {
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

    let timeline_output = report::timeline::from_args(parsed);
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
    if parsed.flag("--run-dir") && !session_mode {
        return Err(cli::CliError::usage(
            "--run-dir requires --monitor stdio, --dev-monitor or --qmp",
        ));
    }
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
        boot_interactive,
        session_mode,
        max_reboots,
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
    let options = rhetsim_control::execute::RunOptions {
        run_time_ns: budget.run_time_ns,
        quantum_ns: budget.quantum_ns,
        steps: preparation.boot_steps(),
        max_reboots,
        checker_mode,
        timeline: timeline_output
            .as_ref()
            .map(|output| Arc::clone(&output.handle)),
    };
    if session_mode {
        match monitor::run(
            &preparation,
            parsed,
            checker_mode,
            &options,
            stdio_monitor,
            dev_monitor.as_deref(),
            qmp_monitor.as_deref(),
            budget.monitor_time_limit,
            Some(source_kind(source)),
            context
                .scenario
                .as_ref()
                .map(|scenario| scenario.markers.as_slice())
                .unwrap_or(&[]),
        ) {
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
    let build = |checker_mode, timeline| preparation.build_platform(checker_mode, timeline);
    let result = rhetsim_control::execute::execute(&options, build, &mut on_checker);
    match result {
        Ok(report) => {
            summary.executed = report.executed;
            if let Some(pass) = &context.cross_model {
                let catalog = crate::catalog().map_err(cli::CliError::runtime)?;
                crate::cross_model::record_pass(pass, &report.built, &catalog);
            }
            let finish_result = preparation.finish(timeline_output.as_ref());
            if report.executed {
                if let Some(output) = &timeline_output {
                    report::timeline::finish(output);
                }
            }
            finish_result
        }
        Err(rhetsim_control::execute::ExecuteError::Build(error)) => {
            Err(cli::CliError::runtime(error))
        }
        Err(rhetsim_control::execute::ExecuteError::StartScope(error)) => {
            Err(cli::CliError::runtime(error))
        }
        Err(rhetsim_control::execute::ExecuteError::Run(error)) => {
            if let Some(output) = &timeline_output {
                report::timeline::finish(output);
            }
            Err(cli::CliError::runtime(format!("Simulation error: {error}")))
        }
        Err(rhetsim_control::execute::ExecuteError::InvalidInput(error)) => {
            Err(cli::CliError::usage(error))
        }
        Err(rhetsim_control::execute::ExecuteError::Boot(error)) => {
            Err(cli::CliError::runtime(error))
        }
    }
}

/// First PLIC source used for the root ports' INTA#..INTD# lines. Each used
/// root port reserves four consecutive sources.
const PCI_INTX_IRQ_BASE: u32 = 32;
const PCI_INTX_LINES_PER_PORT: u32 = 4;
/// Parse a `--memory` override for manifest-mode boots.
fn memory_override_size(parsed: &ParsedArgs) -> Result<Option<u64>, cli::CliError> {
    let Some(value) = parsed.str("-m") else {
        return Ok(None);
    };
    match quick::parse_size(&value) {
        Ok(size) if size > 0 => Ok(Some(size)),
        _ => Err(cli::CliError::usage(format!(
            "invalid memory size '{value}'"
        ))),
    }
}

/// Convert CLI flags into the control-plane manifest override payload.
pub(crate) fn boot_overrides_from_args(
    parsed: &ParsedArgs,
) -> Result<rhetsim_control::BootOverrides, cli::CliError> {
    let memory = memory_override_size(parsed)?;
    let sd_image = match parsed.str("--sd-image") {
        Some(path) => {
            let resolved = Path::new(&path);
            let image = if resolved.is_absolute() {
                resolved.to_path_buf()
            } else {
                std::env::current_dir()
                    .map_err(|error| cli::CliError::runtime(format!("current dir: {error}")))?
                    .join(resolved)
            };
            Some(image.to_string_lossy().into_owned())
        }
        None => None,
    };
    let boot_path = |flag: &str| -> Result<Option<String>, cli::CliError> {
        match parsed.str(flag) {
            Some(value) => Ok(Some(
                std::path::absolute(&value)
                    .map_err(|error| cli::CliError::runtime(format!("resolve {flag}: {error}")))?
                    .to_string_lossy()
                    .into_owned(),
            )),
            None => Ok(None),
        }
    };
    let addr = |flag: &str| -> Result<Option<u64>, cli::CliError> {
        if parsed.str(flag).is_some() {
            Ok(Some(parsed.addr_checked(flag, 0)?))
        } else {
            Ok(None)
        }
    };
    Ok(rhetsim_control::BootOverrides {
        memory,
        sd_image,
        virtio_blk: parsed.str_all("--virtio-blk"),
        virtio_net: parsed.flag("--virtio-net"),
        net_backend: parsed.str("--net-backend"),
        pci_virtio_blk: parsed.str_all("--pci-virtio-blk"),
        pci_virtio_net: parsed.flag("--pci-virtio-net"),
        pci_net_backend: parsed.str("--pci-net-backend"),
        firmware: boot_path("--firmware")?,
        kernel: boot_path("--kernel")?,
        initrd: boot_path("--initrd")?,
        dtb: boot_path("--dtb")?,
        kernel_addr: addr("--kernel-addr")?,
        dtb_addr: addr("--dtb-addr")?,
        initrd_addr: addr("--initrd-addr")?,
        append: parsed.str("--append").or_else(|| parsed.str("-append")),
    })
}

/// Shared timing adapter over a realized unit's `TimingModel` view.
pub(crate) struct UnitTimingModel {
    unit: Arc<Mutex<Box<dyn Unit>>>,
}

impl UnitTimingModel {
    pub(crate) fn new(unit: Arc<Mutex<Box<dyn Unit>>>) -> Self {
        Self { unit }
    }
}

impl SharedTimingModel for UnitTimingModel {
    fn next_event_ns(&self) -> Option<u64> {
        let mut guard = self.unit.lock_or_recover();
        guard.timing_model()?.next_event_ns()
    }

    fn advance_ns(&self, now_ns: u64) -> OmniResult<()> {
        let mut guard = self.unit.lock_or_recover();
        match guard.timing_model() {
            Some(model) => model.advance(now_ns),
            None => Ok(()),
        }
    }

    fn timing_kind(&self) -> TimingKind {
        let mut guard = self.unit.lock_or_recover();
        guard
            .timing_model()
            .map(|model| model.timing_kind())
            .unwrap_or(TimingKind::Loose)
    }

    fn take_events(&self) -> u32 {
        let mut guard = self.unit.lock_or_recover();
        guard
            .timing_model()
            .map(|model| model.take_events())
            .unwrap_or(0)
    }
}

// ── Generic scheduler path ────────────────────────────────────

/// Parse repeatable `--dump-mem ADDR:LEN` options; values are hexadecimal and
/// may carry a `0x` prefix.
fn parse_mem_dumps(parsed: &ParsedArgs) -> Result<Vec<(u64, usize)>, cli::CliError> {
    parsed
        .str_all("--dump-mem")
        .iter()
        .map(|spec| parse_mem_dump_spec(spec))
        .collect()
}

/// Parse repeatable `--dump-mem-bin ADDR:LEN:PATH` options; the path names a
/// file that receives the raw guest DRAM bytes at exit.
fn parse_mem_bin_dumps(parsed: &ParsedArgs) -> Result<Vec<(u64, usize, String)>, cli::CliError> {
    parsed
        .str_all("--dump-mem-bin")
        .into_iter()
        .map(|spec| {
            let mut parts = spec.splitn(3, ':');
            let (Some(addr), Some(len), Some(path)) = (parts.next(), parts.next(), parts.next())
            else {
                return Err(cli::CliError::usage(format!(
                    "invalid --dump-mem-bin '{spec}' (want ADDR:LEN:PATH)"
                )));
            };
            let (addr, len) = parse_mem_dump_spec(&format!("{addr}:{len}"))?;
            Ok((addr, len, path.to_string()))
        })
        .collect()
}

/// One `--child-uart-input-at` chunk resolved to an active child index.
#[derive(Debug)]
pub struct ChildUartInputSpec {
    pub child: usize,
    pub at_ticks: u64,
    pub path: std::path::PathBuf,
}

/// Resolve a child domain name to its active-child index.
fn child_index(children: &[rhetsim_kit::DomainPath], domain: &str) -> Option<usize> {
    children.iter().position(|path| path.as_str() == domain)
}

/// Parse repeatable `--child-uart-input-at DOMAIN:MS:PATH` chunks. Input files
/// are read by the caller so parse errors stay separate from read errors.
pub fn parse_child_uart_inputs(
    parsed: &ParsedArgs,
    timebase_hz: u64,
    children: &[rhetsim_kit::DomainPath],
) -> Result<Vec<ChildUartInputSpec>, String> {
    let mut specs = Vec::new();
    for spec in parsed.str_all("--child-uart-input-at") {
        let mut parts = spec.splitn(3, ':');
        let (Some(domain), Some(millis), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(format!(
                "invalid --child-uart-input-at '{spec}' (want DOMAIN:MS:PATH)"
            ));
        };
        let child = child_index(children, domain).ok_or_else(|| {
            format!("--child-uart-input-at: '{domain}' is not an active child domain")
        })?;
        let millis: u64 = millis.trim().parse().map_err(|_| {
            format!("invalid child input delay '{millis}' in --child-uart-input-at")
        })?;
        specs.push(ChildUartInputSpec {
            child,
            at_ticks: millis.saturating_mul(timebase_hz / 1000),
            path: std::path::PathBuf::from(path),
        });
    }
    Ok(specs)
}

/// Parse repeatable `--child-stop-marker DOMAIN:MARKER` options. A marker must
/// match a complete child UART output line.
pub fn parse_child_stop_markers(
    parsed: &ParsedArgs,
    children: &[rhetsim_kit::DomainPath],
) -> Result<Vec<(usize, Vec<u8>)>, String> {
    let mut markers = Vec::new();
    for spec in parsed.str_all("--child-stop-marker") {
        let Some((domain, marker)) = spec.split_once(':') else {
            return Err(format!(
                "invalid --child-stop-marker '{spec}' (want DOMAIN:MARKER)"
            ));
        };
        if marker.is_empty() {
            return Err(format!("--child-stop-marker '{spec}' has an empty marker"));
        }
        let child = child_index(children, domain).ok_or_else(|| {
            format!("--child-stop-marker: '{domain}' is not an active child domain")
        })?;
        markers.push((child, marker.as_bytes().to_vec()));
    }
    Ok(markers)
}

/// Parse repeatable `--uart-input-at MS:PATH` chunks; `MS` is guest time in
/// milliseconds.
fn parse_timed_uart_inputs(
    parsed: &ParsedArgs,
    flag: &str,
    timebase_hz: u64,
) -> Result<Vec<(u64, Vec<u8>)>, cli::CliError> {
    parsed
        .str_all(flag)
        .into_iter()
        .map(|spec| {
            let Some((delay, path)) = spec.split_once(':') else {
                return Err(cli::CliError::usage(format!(
                    "invalid {flag} '{spec}' (want MS:PATH)"
                )));
            };
            let millis: u64 = delay
                .trim()
                .parse()
                .map_err(|_| cli::CliError::usage(format!("invalid delay '{delay}' in {flag}")))?;
            let data = std::fs::read(path).map_err(|e| {
                cli::CliError::runtime(format!("Failed to read UART input '{path}': {e}"))
            })?;
            Ok((millis.saturating_mul(timebase_hz / 1000), data))
        })
        .collect()
}

/// Require `path` to be an existing FIFO; print a clear error otherwise.
fn require_fifo(path: &str, flag: &str) -> Result<(), cli::CliError> {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::metadata(path) {
        Ok(meta) if meta.file_type().is_fifo() => Ok(()),
        Ok(_) => Err(cli::CliError::usage(format!(
            "{flag} '{path}' is not a FIFO (create it with mkfifo)"
        ))),
        Err(error) => Err(cli::CliError::usage(format!("{flag} '{path}': {error}"))),
    }
}

/// Push host bytes from an auxiliary-UART FIFO into the current boot's UART.
/// The FIFO is opened non-blocking so startup does not wait for a writer.
fn aux_uart_fifo_loop(path: &str, slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>>) {
    let Ok(c_path) = std::ffi::CString::new(path) else {
        error!(target: "console", "aux UART FIFO path contains a NUL byte");
        return;
    };
    // SAFETY: `c_path` is a NUL-terminated C string that stays alive for the
    // call; the flags follow the libc `open` contract.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        error!(
            target: "console",
            "Failed to open aux UART FIFO '{path}': {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    // SAFETY: `fd` is a fresh descriptor returned by `open` above; ownership
    // transfers exclusively to `File`.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut buf = [0u8; 256];
    loop {
        match file.read(&mut buf) {
            Ok(0) => std::thread::sleep(Duration::from_millis(10)),
            Ok(n) => {
                let uart = slot.lock_or_recover().clone();
                if let Some(uart) = uart {
                    uart.push_input(&buf[..n]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                warn!(target: "console", "aux UART FIFO '{path}' read failed: {error}");
                break;
            }
        }
    }
}

fn parse_mem_dump_spec(spec: &str) -> Result<(u64, usize), cli::CliError> {
    let Some((addr, len)) = spec.split_once(':') else {
        return Err(cli::CliError::usage(format!(
            "invalid --dump-mem '{spec}' (want ADDR:LEN)"
        )));
    };
    let parse = |value: &str| -> Result<u64, cli::CliError> {
        let value = value.trim();
        let digits = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
            .unwrap_or(value);
        u64::from_str_radix(digits, 16)
            .map_err(|_| cli::CliError::usage(format!("invalid hex value '{value}' in --dump-mem")))
    };
    Ok((parse(addr)?, parse(len)? as usize))
}

/// Hex-dump guest memory ranges through the DRAM unit at exit.
fn dump_guest_memory(dram: &dyn HostMemory, base: u64, ranges: &[(u64, usize)]) {
    for &(addr, len) in ranges {
        let Some(offset) = addr.checked_sub(base) else {
            warn!(target: "boot", "dump range 0x{addr:X} is below DRAM base 0x{base:X}");
            continue;
        };
        let mut buf = vec![0u8; len];
        if let Err(err) = dram.read_bytes(offset, &mut buf) {
            warn!(target: "boot", "dump of 0x{addr:X}+0x{len:X} failed: {err}");
            continue;
        }
        info!(
            target: "boot",
            "memory dump 0x{:X}..0x{:X}:", addr, addr + len as u64
        );
        for (line, chunk) in buf.chunks(16).enumerate() {
            let mut hex = String::with_capacity(chunk.len() * 3);
            for byte in chunk {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x} ");
            }
            info!(
                target: "boot",
                "  {:08X}: {}", addr + (line * 16) as u64, hex.trim_end()
            );
        }
    }
}

/// Write raw guest DRAM ranges to files at exit.
fn dump_guest_memory_bin(dram: &dyn HostMemory, base: u64, ranges: &[(u64, usize, String)]) {
    for (addr, len, path) in ranges {
        let Some(offset) = addr.checked_sub(base) else {
            warn!(target: "boot", "binary dump range 0x{addr:X} is below DRAM base 0x{base:X}");
            continue;
        };
        let mut buf = vec![0u8; *len];
        if let Err(err) = dram.read_bytes(offset, &mut buf) {
            warn!(target: "boot", "binary dump of 0x{addr:X}+0x{len:X} failed: {err}");
            continue;
        }
        match std::fs::write(path, &buf) {
            Ok(()) => info!(
                target: "boot",
                "binary memory dump 0x{:X}..0x{:X} -> {}", addr, addr + *len as u64, path
            ),
            Err(err) => warn!(target: "boot", "writing binary dump '{path}' failed: {err}"),
        }
    }
}

fn flat_manifest(document: &ManifestDocument) -> Option<Manifest> {
    match document {
        ManifestDocument::Author(manifest) => Some(manifest.clone()),
        ManifestDocument::Expanded(expanded) => {
            if expanded.domains.len() != 1 {
                error!(
                    target: "cli",
                    "--flatten requires a single-domain manifest; '{}' has {} domains; \
                     use --print-expanded or --list-domains",
                    expanded.name,
                    expanded.domains.len()
                );
                return None;
            }
            if expanded
                .root()
                .is_some_and(|root| root.execution != ExecutionBinding::Inherit)
            {
                eprintln!("rhetsim: warning: --flatten drops the root domain execution binding");
            }
            expanded.root_manifest()
        }
    }
}

fn apply_fidelity_override(document: &mut ManifestDocument, request: FidelityRequest) {
    match document {
        ManifestDocument::Author(manifest) => {
            for unit in &mut manifest.units {
                unit.fidelity = Some(request);
            }
            for template in &mut manifest.templates {
                template.fidelity = Some(request);
            }
        }
        ManifestDocument::Expanded(expanded) => {
            for domain in &mut expanded.domains {
                for unit in &mut domain.units {
                    unit.fidelity = Some(request);
                }
            }
            for template in &mut expanded.slot_templates {
                template.fidelity = Some(request);
            }
        }
    }
}

fn apply_fidelity_for(document: &mut ManifestDocument, pairs: &[(String, FidelityRequest)]) {
    let request_for = |kind: &str| {
        pairs
            .iter()
            .find(|(pair_kind, _)| pair_kind == kind)
            .map(|(_, request)| *request)
    };
    match document {
        ManifestDocument::Author(manifest) => {
            for unit in &mut manifest.units {
                if let Some(request) = request_for(&unit.kind) {
                    unit.fidelity = Some(request);
                }
            }
            for template in &mut manifest.templates {
                if let Some(request) = request_for(&template.kind) {
                    template.fidelity = Some(request);
                }
            }
        }
        ManifestDocument::Expanded(expanded) => {
            for domain in &mut expanded.domains {
                for unit in &mut domain.units {
                    if let Some(request) = request_for(&unit.kind) {
                        unit.fidelity = Some(request);
                    }
                }
            }
            for template in &mut expanded.slot_templates {
                if let Some(request) = request_for(&template.kind) {
                    template.fidelity = Some(request);
                }
            }
        }
    }
}

fn apply_model_family_override(
    document: &mut ManifestDocument,
    family: &str,
    model: &str,
    catalog: &rhetsim_kit::ComponentCatalog,
    warnings: &mut Vec<String>,
) {
    let mut apply = |id: &str,
                     unit_kind: &str,
                     config: &mut serde_json::Value,
                     fidelity: &mut Option<FidelityRequest>| {
        let declared = catalog
            .get(unit_kind)
            .is_some_and(|class| class.behavior.model_family.as_deref() == Some(family));
        if !declared {
            return;
        }
        if !config.is_object() {
            *config = serde_json::json!({});
        }
        let profile = config
            .get("timing_profile")
            .and_then(|value| value.as_str());
        let request = match model {
            "functional" => FidelityRequest::Functional,
            _ => match profile {
                Some("accurate") | Some("approximate") => FidelityRequest::Accurate,
                _ => FidelityRequest::Balanced,
            },
        };
        *fidelity = Some(request);
        warnings.push(format!(
            "unit '{}': model override mapped to fidelity '{}'; use --fidelity-for instead",
            id,
            request.name()
        ));
    };
    match document {
        ManifestDocument::Author(manifest) => {
            for unit in &mut manifest.units {
                apply(&unit.id, &unit.kind, &mut unit.config, &mut unit.fidelity);
            }
            for template in &mut manifest.templates {
                apply(
                    &template.id,
                    &template.kind,
                    &mut template.config,
                    &mut template.fidelity,
                );
            }
        }
        ManifestDocument::Expanded(expanded) => {
            for domain in &mut expanded.domains {
                for unit in &mut domain.units {
                    apply(&unit.id, &unit.kind, &mut unit.config, &mut unit.fidelity);
                }
            }
            for template in &mut expanded.slot_templates {
                apply(
                    &template.id,
                    &template.kind,
                    &mut template.config,
                    &mut template.fidelity,
                );
            }
        }
    }
}

fn expand_document(
    document: &ManifestDocument,
) -> Result<rhetsim_manifest::ExpandedManifest, String> {
    let catalog = catalog()?;
    let expanded = document
        .to_expanded_with_catalog(&catalog)
        .map_err(|error| error.to_string())?;
    Ok(expanded)
}

fn report_checker(checker: Option<&Arc<MemChecker>>) {
    let Some(checker) = checker else {
        return;
    };
    let violations = checker.violations();
    if violations.is_empty() {
        info!(target: "checker", "no access violations");
        return;
    }
    warn!(
        target: "checker",
        "{} access violation(s)",
        violations.len()
    );
    for violation in violations.iter().take(20) {
        warn!(target: "checker", "{violation}");
    }
    if violations.len() > 20 {
        warn!(
            target: "checker",
            "{} more violation(s) suppressed",
            violations.len() - 20
        );
    }
}

pub fn parse_checker(value: &str) -> Option<CheckerMode> {
    match value {
        "off" => Some(CheckerMode::Off),
        "warn" => Some(CheckerMode::Warn),
        "fail" => Some(CheckerMode::Fail),
        _ => None,
    }
}

fn parse_fidelity(value: &str) -> Option<FidelityRequest> {
    match value {
        "fast" => Some(FidelityRequest::Fast),
        "balanced" => Some(FidelityRequest::Balanced),
        "accurate" => Some(FidelityRequest::Accurate),
        "functional" => Some(FidelityRequest::Functional),
        "analytical" => Some(FidelityRequest::Analytical),
        "loose" => Some(FidelityRequest::Loose),
        "approximate" => Some(FidelityRequest::Approximate),
        "cycle_accurate" => Some(FidelityRequest::CycleAccurate),
        _ => None,
    }
}

/// Parse `kind=level[,kind=level]` into per-kind fidelity overrides.
fn parse_fidelity_for(value: &str) -> Option<Vec<(String, FidelityRequest)>> {
    let mut pairs = Vec::new();
    for entry in value.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (kind, level) = entry.split_once('=')?;
        let kind = kind.trim();
        if kind.is_empty() {
            return None;
        }
        pairs.push((kind.to_string(), parse_fidelity(level.trim())?));
    }
    if pairs.is_empty() {
        None
    } else {
        Some(pairs)
    }
}

pub(crate) fn cfg_bool(config: &serde_json::Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn model_guarantees_text(guarantees: &rhetsim_kit::class::ModelGuarantees) -> String {
    let mut flags = Vec::new();
    if guarantees.io_contract {
        flags.push("io");
    }
    if guarantees.preserves_invariant_metrics {
        flags.push("invariant");
    }
    if guarantees.latency_modeled {
        flags.push("latency");
    }
    if guarantees.deferred_completion {
        flags.push("deferred");
    }
    if guarantees.deterministic {
        flags.push("deterministic");
    }
    flags.join(",")
}

// ── Raw terminal mode ─────────────────────────────────────────

struct RawTermGuard {
    orig: libc::termios,
}

impl RawTermGuard {
    fn enter() -> Self {
        // SAFETY: `orig` is a writable termios buffer and stdin is a valid
        // descriptor; tcgetattr/tcsetattr operate on the calling terminal.
        unsafe {
            let mut orig: libc::termios = std::mem::zeroed();
            libc::tcgetattr(libc::STDIN_FILENO, &mut orig);
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            // Keep output newline translation: cfmakeraw() clears OPOST, which
            // would make every simulator log and guest "\n" continue at the
            // previous column instead of returning to the left margin.
            raw.c_oflag |= libc::OPOST | libc::ONLCR;
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw);
            Self { orig }
        }
    }
}

impl Drop for RawTermGuard {
    fn drop(&mut self) {
        // SAFETY: `self.orig` was filled by `tcgetattr` and remains a valid
        // termios record for stdin.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig);
        }
    }
}
