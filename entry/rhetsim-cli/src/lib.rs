//! rhetsim-cli — load manifest, instantiate platform, run simulation

mod authoring;
mod boot;
mod cli;
mod completion;
mod composition;
mod dev_monitor;
mod frontend;
mod inspect;
mod ip;

pub(crate) use boot::plan::{boot_plan, BootPlan};
pub(crate) use composition::builder::build_platform;
pub(crate) use composition::catalog::catalog;
pub(crate) use report::listing::{
    print_boot_plan, print_boundaries, print_domains, print_power, print_scopes,
};
mod monitor;
mod mttcg;
mod options_generated {
    include!(concat!(env!("OUT_DIR"), "/options_generated.rs"));
}
mod profiles;
mod qmp_monitor;
mod quick;
mod replay;
mod report;
mod subcommands;
#[cfg(target_arch = "x86_64")]
use cli::args::ParsedArgs;
use rhetsim_bus_pci::PciHost;
use rhetsim_component::{ExecutionBinding, ScopeId};
use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingCoordinator};
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::diag::{trace as trace_cat, TraceCategory};
use rhetsim_core::error::OmniResult;

use rhetsim_core::host::{ConsoleIo, HostMemory};
use rhetsim_core::irq::IrqSink;
use rhetsim_core::unit::Unit;
use rhetsim_cpu_riscv::{csr, RiscvIrqLine};
use rhetsim_fdt::{ChosenPatch, Fdt, Node, Property};
use rhetsim_intc_clint::{Clint, ClintLine};
use rhetsim_intc_plic::PlicContextLine;
use rhetsim_manifest::manifest::Manifest;
use rhetsim_manifest::{
    Boundary, BoundaryState, DomainView, ExpandedUnit, FidelityRequest, ManifestDocument,
};
use rhetsim_misc_sifive_test::{SIFIVE_TEST_BASE, SIFIVE_TEST_SIZE};
use rhetsim_realizer::BootBoundaryView;
use rhetsim_virtio::VIRTIO_MMIO_SIZE;
use rhetsim_virtio_net::NetBackendKind;
use std::io::{Read as IoRead, Write as IoWrite};
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// CLINT timebase of the reference platforms (DTB `timebase-frequency`).
const TIMEBASE_HZ: u64 = 10_000_000;

/// Convert CLINT mtime ticks to simulated nanoseconds.
pub(crate) fn clint_ticks_to_ns(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000_000_000 / TIMEBASE_HZ)
}
/// Interactive idle advances virtual time in 10 ms slices for input latency.
const IDLE_SLICE_TICKS: u64 = TIMEBASE_HZ / 100;
/// Batch idle jumps at most this much virtual time per iteration.
const IDLE_BATCH_JUMP: u64 = TIMEBASE_HZ;
/// Timer deadlines further out than one hour are treated as "no timer".
const IDLE_HORIZON_TICKS: u64 = 3600 * TIMEBASE_HZ;
/// Safety bound on consecutive capped batch fast-forwards.
const IDLE_BATCH_ROUNDS: u64 = 10_000;
/// Marker printed by the initramfs /init.
const INIT_OK_MARKER: &[u8] = b"RHETSIM_INIT_OK";
use goblin::elf::program_header::PT_LOAD;
use goblin::elf::Elf;
use tracing::{debug, error, info, trace, warn};

struct LoadedImage {
    entry: Option<u64>,
}

fn load_image(
    cpu: &mut rhetsim_cpu_riscv::RiscvCpu,
    data: &[u8],
    default_addr: u64,
    dram_base: u64,
    label: &str,
) -> Result<LoadedImage, cli::CliError> {
    if data.len() >= 4 && &data[..4] == b"\x7fELF" {
        load_elf(cpu, data, dram_base, label)
    } else {
        let offset = default_addr - dram_base;
        cpu.load_binary(data, offset);
        info!(target: "loader", "  {label:<10} {:>8} bytes -> 0x{:08X} (raw binary)", data.len(), default_addr);
        trace!(target: trace_cat::LOADER, label = %label, addr = format_args!("0x{:08X}", default_addr), size = data.len(), "load raw");
        Ok(LoadedImage { entry: None })
    }
}

fn load_elf(
    cpu: &mut rhetsim_cpu_riscv::RiscvCpu,
    data: &[u8],
    dram_base: u64,
    label: &str,
) -> Result<LoadedImage, cli::CliError> {
    let elf = Elf::parse(data)
        .map_err(|e| cli::CliError::runtime(format!("Failed to parse {label} ELF: {e}")))?;
    let mut total_loaded = 0usize;
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    for phdr in &elf.program_headers {
        if phdr.p_type != PT_LOAD || phdr.p_filesz == 0 {
            continue;
        }
        let file_off = phdr.p_offset as usize;
        let file_end = file_off + phdr.p_filesz as usize;
        if file_end > data.len() {
            return Err(cli::CliError::runtime(format!(
                "{label} ELF: PT_LOAD segment exceeds file size"
            )));
        }
        let seg_data = &data[file_off..file_end];
        let vaddr = phdr.p_vaddr;
        let offset = vaddr - dram_base;
        cpu.load_binary(seg_data, offset);
        trace!(
            target: trace_cat::LOADER,
            label = %label,
            vaddr = format_args!("0x{:08X}", vaddr),
            filesz = phdr.p_filesz,
            memsz = phdr.p_memsz,
            "load segment"
        );
        total_loaded += seg_data.len();
        lo = lo.min(vaddr);
        hi = hi.max(vaddr + phdr.p_memsz);
    }
    info!(target: "loader", "  {label:<10} {:>8} bytes -> 0x{:08X}..0x{:08X} (ELF, entry 0x{:X})",
        total_loaded, lo, hi, elf.entry);
    Ok(LoadedImage {
        entry: Some(elf.entry),
    })
}

fn print_help(
    binary: cli::Binary,
    include_dev: bool,
    topic: Option<&str>,
) -> Result<(), cli::CliError> {
    match options_generated::help_text_for(binary.key(), include_dev, topic) {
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
fn interactive_enabled(parsed: &crate::cli::args::ParsedArgs) -> bool {
    !parsed.flag("--batch") && !parsed.flag("-nographic")
}

/// Whether the document's boot description boots Linux (firmware or bzImage).
#[cfg(target_arch = "x86_64")]
fn document_boots_linux(document: &ManifestDocument, manifest_dir: &Path) -> bool {
    document.boot().is_some_and(|boot| {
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
        rhetsim_cpu_x86::boot_boots_linux(&ctx)
    })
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
///
/// Shared by the `rhetsim-cli` and `rhetsim` entry points (and available as a
/// library for other frontends).
pub fn run_cli() {
    run_cli_for(cli::Binary::Cli);
}

/// Run the `rhetsim-test` test/CI frontend with the process arguments.
pub fn run_test_cli() {
    run_cli_for(cli::Binary::Test);
}

fn raw_args_request_error_json(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--error-json" || arg.starts_with("--error-json="))
}

fn run_cli_for(binary: cli::Binary) {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let error_json = raw_args_request_error_json(&raw_args);
    if let Err(error) = run_cli_inner(binary) {
        if error_json {
            let kind = match error {
                cli::CliError::Usage(_) => "usage",
                cli::CliError::Runtime(_) => "runtime",
                cli::CliError::Skip(_) => "skip",
            };
            let payload = serde_json::json!({
                "error": {
                    "binary": binary.key(),
                    "kind": kind,
                    "exit_code": error.exit_code(),
                    "message": error.message(),
                },
            });
            match serde_json::to_string(&payload) {
                Ok(text) => eprintln!("{text}"),
                Err(_) => eprintln!(
                    "{{\"error\":{{\"binary\":\"{}\",\"kind\":\"{}\",\"exit_code\":{},\"message\":\"{}\"}}}}",
                    binary.key(),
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
            eprintln!("{}: {prefix}: {}", binary.key(), error.message());
        }
        std::process::exit(error.exit_code());
    }
}

fn run_cli_inner(binary: cli::Binary) -> Result<(), cli::CliError> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        options_generated::print_usage_for(binary.key());
        return Err(cli::CliError::usage(""));
    }

    let parsed = ParsedArgs::parse_for(binary, &args).map_err(cli::usage_error)?;

    if parsed.flag("--help") || parsed.flag("--help-all") {
        let include_dev = parsed.flag("--help-all") || binary.includes_dev_help_by_default();
        let topic = help_topic(&args);
        if topic.is_some() && args.len() > 3 {
            return Err(cli::usage_error("help accepts at most one topic"));
        }
        return print_help(binary, include_dev, topic);
    }
    if parsed.flag("--version") {
        print!("{}", options_generated::version_text_for(binary.key()));
        return Ok(());
    }
    composition::plugins::init_from_args(&parsed)?;
    if parsed.flag("--list-machines") {
        return frontend::list_machines(&parsed);
    }
    if parsed.flag("--list-units") {
        return frontend::list_units(&parsed);
    }
    if parsed.flag("--print-models") {
        return frontend::print_models(&parsed);
    }
    if parsed.flag("--list-observability") {
        return frontend::list_observability(&parsed);
    }

    let diag = cli::logging::init(&args)?;

    match parsed.positionals().first().map(String::as_str) {
        Some("run") => return frontend::run_command(&parsed, &diag, binary),
        Some("inspect") => return subcommands::inspect_command(&parsed, binary),
        Some("validate") => return subcommands::validate_command(&parsed, binary),
        Some("evidence") => return subcommands::evidence_command(&parsed, binary),
        Some("completion") => return subcommands::completion_command(&parsed, binary),
        Some("component") => return authoring::component_command(&parsed, binary),
        Some("conformance") => return authoring::conformance_command(&parsed, binary),
        Some("ip") => return ip::ip_command(&parsed, binary),
        _ => {}
    }
    if quick::is_quick_flag_for(binary, &args[1]) {
        return quick::run(&parsed, &diag, binary);
    }

    frontend::run_manifest_mode(&parsed, &diag, binary)
}

/// Resolved simulation time budget and quantum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimeBudget {
    pub(crate) run_time_ns: u64,
    pub(crate) quantum_ns: u64,
    pub(crate) monitor_time_limit: Option<u64>,
}

/// Resolve `--run-time` / `--quantum` (or the seconds-based x86
/// `--boot-timeout`) against scenario defaults and mode defaults.
///
/// `default_run_time` preserves the mode default: 10 µs for generic manifest
/// platforms and 10 s for x86 Linux bzImage platforms. Interactive monitors
/// have no time limit unless the CLI or scenario requests one.
pub(crate) fn resolve_time_budget(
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
pub(crate) struct RunContext {
    /// Non-interactive selection for `rhetsim run` on a non-TTY.
    pub auto_batch: bool,
    /// Enable the user monitor by default for `rhetsim run` on a TTY.
    pub auto_monitor: bool,
    /// Optional scenario metadata and default run options.
    pub scenario: Option<rhetsim_control::ScenarioMeta>,
}

impl RunContext {
    /// Derive the `rhetsim run` defaults from terminal state and CLI flags.
    pub(crate) fn for_run(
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
        }
    }
}

fn source_kind(source: &rhetsim_control::ManifestSource) -> &'static str {
    match source {
        rhetsim_control::ManifestSource::Quick { .. } => "quick",
        rhetsim_control::ManifestSource::File(_) => "manifest",
        rhetsim_control::ManifestSource::Scenario(_) => "scenario",
    }
}

fn route_kind(route: rhetsim_control::execute::DocumentRoute) -> &'static str {
    match route {
        rhetsim_control::execute::DocumentRoute::Platform => "platform",
        rhetsim_control::execute::DocumentRoute::FirmwareBoot => "firmware_boot",
    }
}

fn checker_kind(mode: CheckerMode) -> &'static str {
    match mode {
        CheckerMode::Off => "off",
        CheckerMode::Warn => "warn",
        CheckerMode::Fail => "fail",
    }
}

/// Run a document through the shared frontend and, for the test binary,
/// write the requested deterministic report on success or runtime failure.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_document(
    document: &ManifestDocument,
    manifest_dir: &Path,
    source: &rhetsim_control::ManifestSource,
    parsed: &crate::cli::args::ParsedArgs,
    diag: &crate::cli::logging::Options,
    checker_mode: CheckerMode,
    context: RunContext,
    binary: cli::Binary,
) -> Result<(), cli::CliError> {
    let report_paths = if binary == cli::Binary::Test {
        report::test_run::ReportPaths::from_args(parsed)?
    } else {
        None
    };
    let mut report_context = report::test_run::ReportContext::new(document.name());
    report_context.source = Some(source_kind(source));
    let result = run_document_inner(
        document,
        manifest_dir,
        source,
        parsed,
        diag,
        checker_mode,
        context,
        &mut report_context,
    );
    match result {
        Ok(()) => {
            if let Some(paths) = &report_paths {
                report::test_run::write(paths, &report_context, true, 0)
                    .map_err(cli::CliError::runtime)?;
            }
            Ok(())
        }
        Err(cli::CliError::Usage(message)) => Err(cli::CliError::Usage(message)),
        Err(cli::CliError::Skip(message)) => Err(cli::CliError::Skip(message)),
        Err(cli::CliError::Runtime(message)) => {
            if let Some(paths) = &report_paths {
                if let Err(error) =
                    report::test_run::write(paths, &report_context, false, cli::EXIT_RUNTIME)
                {
                    return Err(cli::CliError::runtime(format!(
                        "{message} (also failed to write test report: {error})"
                    )));
                }
            }
            Err(cli::CliError::Runtime(message))
        }
    }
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
    report_context: &mut report::test_run::ReportContext,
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

    // The EM-1 adapter folds the K230 soc/little/big description into the
    // single dual-core machine `boot_riscv_linux` boots. Preflight listings
    // above keep showing the authored document.
    let (document, em1) = composition::adapters::em1::fold(manifest_dir, document)
        .map_err(|error| cli::CliError::runtime(format!("EM-1 adapter: {error}")))?;

    let route =
        rhetsim_control::execute::document_route(&document, parsed.str("--firmware").is_some());
    report_context.route = Some(route_kind(route));
    report_context.checker = Some(checker_kind(checker_mode));
    if context.auto_monitor
        && !explicit_monitor
        && !parsed.flag("--batch")
        && !parsed.flag("-nographic")
        && route == rhetsim_control::execute::DocumentRoute::Platform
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
    if session_mode && route == rhetsim_control::execute::DocumentRoute::FirmwareBoot {
        return Err(cli::CliError::usage(
            "--monitor/--dev-monitor/--qmp are not available on the firmware boot path yet",
        ));
    }

    // A Linux bzImage/firmware boot needs seconds of guest time, unlike flat
    // payloads.
    #[cfg(target_arch = "x86_64")]
    let bzimage_manifest = document_boots_linux(&document, manifest_dir);
    #[cfg(not(target_arch = "x86_64"))]
    let bzimage_manifest = false;
    let default_run_time = if bzimage_manifest {
        10_000_000_000
    } else {
        10_000
    };
    let default_quantum = if bzimage_manifest {
        100_000_000
    } else {
        1_000_000
    };
    let scenario_run = context.scenario.as_ref().map(|scenario| &scenario.run);
    let kvm_platform = route == rhetsim_control::execute::DocumentRoute::Platform
        && document_uses_kvm_backend(&document);
    let budget = resolve_time_budget(
        parsed,
        default_run_time,
        default_quantum,
        scenario_run,
        kvm_platform,
    )?;
    report_context.run_time_ns = Some(budget.run_time_ns);
    report_context.quantum_ns = Some(budget.quantum_ns);
    let max_reboots = if parsed.flag("--max-reboots") {
        parsed.num_checked("--max-reboots", 0)?
    } else {
        scenario_run.and_then(|run| run.max_reboots).unwrap_or(0)
    };
    let options = rhetsim_control::execute::RunOptions {
        run_time_ns: budget.run_time_ns,
        quantum_ns: budget.quantum_ns,
        max_reboots,
        checker_mode,
        timeline: timeline_output
            .as_ref()
            .map(|output| Arc::clone(&output.handle)),
    };
    if session_mode {
        match monitor::run(
            &document,
            manifest_dir,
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
                report_context.executed = executed;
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
    let build =
        |checker_mode, timeline| build_platform(&document, manifest_dir, checker_mode, timeline);
    let boot = |document: &ManifestDocument,
                manifest_dir: &Path,
                _options: &rhetsim_control::execute::RunOptions|
     -> Result<bool, rhetsim_control::execute::ExecuteError> {
        let mut expanded = expand_document(document).map_err(|error| {
            rhetsim_control::execute::ExecuteError::Boot(format!(
                "Error expanding manifest: {error}"
            ))
        })?;
        apply_boot_overrides(&mut expanded, parsed, manifest_dir).map_err(|error| match error {
            cli::CliError::Usage(message) => {
                rhetsim_control::execute::ExecuteError::InvalidInput(message)
            }
            cli::CliError::Runtime(message) => {
                rhetsim_control::execute::ExecuteError::Boot(message)
            }
            cli::CliError::Skip(message) => rhetsim_control::execute::ExecuteError::Boot(message),
        })?;
        let mut plan = boot_plan(&expanded, manifest_dir)
            .map_err(rhetsim_control::execute::ExecuteError::Boot)?;
        let interactive = !context.auto_batch && interactive_enabled(parsed);
        let requested_steps =
            if parsed.flag("--steps") {
                Some(parsed.num_checked("--steps", 100_000_000u64).map_err(
                    |error| match error {
                        cli::CliError::Usage(message) => {
                            rhetsim_control::execute::ExecuteError::InvalidInput(message)
                        }
                        cli::CliError::Runtime(message) => {
                            rhetsim_control::execute::ExecuteError::Boot(message)
                        }
                        cli::CliError::Skip(message) => {
                            rhetsim_control::execute::ExecuteError::Boot(message)
                        }
                    },
                )?)
            } else {
                None
            };
        let max_steps = if interactive {
            u64::MAX
        } else {
            requested_steps.unwrap_or(100_000_000u64)
        };
        boot::arch::boot_firmware(
            &mut plan,
            manifest_dir,
            parsed,
            max_steps,
            interactive,
            diag,
            timeline_output.as_ref(),
            em1.as_ref(),
        )
        .map_err(|error| match error {
            cli::CliError::Usage(message) => {
                rhetsim_control::execute::ExecuteError::InvalidInput(message)
            }
            cli::CliError::Runtime(message) => {
                rhetsim_control::execute::ExecuteError::Boot(message)
            }
            cli::CliError::Skip(message) => rhetsim_control::execute::ExecuteError::Boot(message),
        })?;
        Ok(true)
    };
    let result = rhetsim_control::execute::execute_document(
        route,
        &document,
        manifest_dir,
        &options,
        build,
        boot,
        &mut on_checker,
    );
    match result {
        Ok(report) => {
            report_context.executed = report.executed;
            if report.executed && route == rhetsim_control::execute::DocumentRoute::Platform {
                if let Some(output) = &timeline_output {
                    report::timeline::finish(output);
                }
            }
            Ok(())
        }
        Err(rhetsim_control::execute::ExecuteError::Build(error)) => Err(cli::CliError::runtime(
            format!("Error building platform: {error}"),
        )),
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

// ── Boot path: firmware + kernel direct execution ─────────────

enum IdleOutcome {
    /// At least one parked hart woke on a pending interrupt.
    Woke,
    /// Virtual time advanced but the next deadline is still ahead.
    Continue,
    /// No enabled wake source exists; WFI must behave as a NOP.
    NoSource,
}

/// Earliest enabled timer deadline across the parked harts. `Some(0)` means a
/// timer is already due; deadlines beyond [`IDLE_HORIZON_TICKS`] are ignored.
pub(crate) fn next_idle_delta(
    clint: &Clint,
    cpus: &[rhetsim_cpu_riscv::RiscvCpu],
    device_deadline: Option<u64>,
) -> Option<u64> {
    let mtime = clint.mtime();
    let mut best: Option<u64> = None;
    for (hart, cpu) in cpus.iter().enumerate() {
        if cpu.is_halted() {
            continue;
        }
        let mie = cpu.csr().mie;
        if mie & csr::MIP_MTIP != 0 {
            let deadline = clint.mtimecmp(hart);
            if deadline <= mtime {
                return Some(0);
            }
            let delta = deadline - mtime;
            if delta <= IDLE_HORIZON_TICKS {
                best = Some(best.map_or(delta, |b| b.min(delta)));
            }
        }
        if cpu.csr().sstc_active && mie & csr::MIP_STIP != 0 {
            let now = cpu.time();
            let deadline = cpu.csr().stimecmp;
            if deadline <= now {
                return Some(0);
            }
            let delta = deadline - now;
            if delta <= IDLE_HORIZON_TICKS {
                best = Some(best.map_or(delta, |b| b.min(delta)));
            }
        }
    }
    if let Some(deadline) = device_deadline {
        if deadline <= mtime {
            return Some(0);
        }
        let delta = deadline - mtime;
        best = Some(best.map_or(delta, |b| b.min(delta)));
    }
    best
}

/// Advance virtual time while every non-halted hart is parked in WFI.
///
/// Batch runs jump straight to the next timer deadline (or a capped slice).
/// Interactive runs pace the jump to real time in 10 ms slices and sleep
/// between them, so the host stops spinning while the guest idles and typed
/// input is still polled regularly.
fn idle_wait(
    clint: &Clint,
    cpus: &mut [rhetsim_cpu_riscv::RiscvCpu],
    interactive: bool,
    device_deadline: Option<u64>,
) -> IdleOutcome {
    if cpus
        .iter_mut()
        .any(|cpu| !cpu.is_halted() && cpu.wake_from_wfi())
    {
        return IdleOutcome::Woke;
    }

    let delta = next_idle_delta(clint, cpus, device_deadline);
    let advance = match delta {
        Some(delta) if delta > 0 => delta.min(if interactive {
            IDLE_SLICE_TICKS
        } else {
            IDLE_BATCH_JUMP
        }),
        // No timer: keep the guest clock and input polling moving.
        None if interactive => IDLE_SLICE_TICKS,
        _ => 0,
    };

    if advance > 0 {
        if interactive {
            let seconds = advance as f64 / TIMEBASE_HZ as f64;
            std::thread::sleep(Duration::from_secs_f64(seconds));
        }
        clint.tick(advance);
        for cpu in cpus.iter_mut() {
            if !cpu.is_halted() {
                cpu.advance_idle_time(advance);
            }
        }
        if cpus
            .iter_mut()
            .any(|cpu| !cpu.is_halted() && cpu.wake_from_wfi())
        {
            return IdleOutcome::Woke;
        }
    }

    match delta {
        Some(delta) if delta > advance => IdleOutcome::Continue,
        None if interactive => IdleOutcome::Continue,
        _ => IdleOutcome::NoSource,
    }
}

/// First virtio-mmio window and PLIC source used by `--virtio-blk`.
const VIRTIO_MMIO_FIRST_BASE: u64 = 0x1000_1000;
/// UART0 occupies PLIC source 10; virtio-mmio devices start at source 1.
const VIRTIO_MMIO_FIRST_IRQ: u32 = 1;

/// QEMU-virt PCIe host bridge layout: ECAM at 0x3000_0000 (16 buses) and a
/// 1 GiB 32-bit memory window at 0x4000_0000.
const PCI_ECAM_BASE: u64 = 0x3000_0000;
const PCI_ECAM_SIZE: u64 = 0x0100_0000;
const PCI_MMIO_BASE: u64 = 0x4000_0000;
const PCI_MMIO_SIZE: u64 = 0x4000_0000;
/// First PLIC source used for the root ports' INTA#..INTD# lines. Each used
/// root port reserves four consecutive sources.
const PCI_INTX_IRQ_BASE: u32 = 32;
const PCI_INTX_LINES_PER_PORT: u32 = 4;
/// Root ports are 00:04.0, 00:08.0, ... as created by `PciHost::next_bdf`.
const PCI_ROOT_PORT_FIRST_DEV: u32 = 4;
const PCI_ROOT_PORT_STRIDE: u32 = 4;
/// Device-tree description of the QEMU-virt PCIe host bridge.
#[derive(Clone, Copy)]
struct PciDtSpec {
    ecam_base: u64,
    ecam_size: u64,
    mmio_base: u64,
    mmio_size: u64,
    /// Number of used root ports; one function per port.
    devices: u32,
}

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

/// Patch `/chosen`, the memory size, virtio-mmio nodes and the reset finisher
/// into a DTB.
struct BoundaryDtSpec<'a> {
    base: u64,
    size: u64,
    irq: Option<u32>,
    boundary_id: &'a str,
    side: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn patch_boot_dtb(
    data: &[u8],
    bootargs: Option<&str>,
    initrd: Option<(u64, u64)>,
    memory_size: Option<u64>,
    virtio_nodes: &[(u64, u64, u32)],
    boundary_nodes: &[BoundaryDtSpec<'_>],
    pci: Option<&PciDtSpec>,
    reset_mmio: Option<u64>,
) -> Result<Vec<u8>, String> {
    let mut fdt = Fdt::parse(data).map_err(|error| error.to_string())?;
    fdt.patch_chosen(&ChosenPatch {
        bootargs: bootargs.map(str::to_string),
        initrd,
    })
    .map_err(|error| error.to_string())?;
    if let Some(size) = memory_size {
        let node = find_node_with_device_type(&mut fdt.root, "memory")
            .ok_or_else(|| "DTB has no memory node".to_string())?;
        let base = node
            .cells("reg")
            .and_then(|cells| match cells.as_slice() {
                [high, low, ..] => Some((u64::from(*high) << 32) | u64::from(*low)),
                _ => None,
            })
            .ok_or_else(|| "memory node has no usable reg property".to_string())?;
        node.set_property(Property::cells("reg", &address_size_cells(base, size)));
    }
    if let Some(base) = reset_mmio {
        if let Some(node) = find_test_node(&mut fdt.root) {
            node.name = format!("test@{base:x}");
            node.set_property(Property::cells(
                "reg",
                &address_size_cells(base, SIFIVE_TEST_SIZE),
            ));
        }
    }
    if !virtio_nodes.is_empty() {
        let plic = plic_phandle(&fdt.root).ok_or_else(|| "DTB has no PLIC phandle".to_string())?;
        let nodes: Vec<Node> = virtio_nodes
            .iter()
            .map(|(base, size, irq)| {
                let mut node = Node::new(format!("virtio_mmio@{base:x}"));
                node.set_property(Property::strings("compatible", &["virtio,mmio"]));
                node.set_property(Property::cells("reg", &address_size_cells(*base, *size)));
                node.set_property(Property::cells("interrupt-parent", &[plic]));
                node.set_property(Property::cells("interrupts", &[*irq]));
                node
            })
            .collect();
        let parent = match fdt
            .root
            .children
            .iter()
            .position(|child| child.name == "soc")
        {
            Some(index) => &mut fdt.root.children[index],
            None => &mut fdt.root,
        };
        for node in nodes {
            // Generated DTBs already carry the nodes; only add missing ones.
            if parent.child(&node.name).is_none() {
                parent.add_child(node);
            }
        }
    }
    if !boundary_nodes.is_empty() {
        let plic = if boundary_nodes.iter().any(|node| node.irq.is_some()) {
            Some(plic_phandle(&fdt.root).ok_or_else(|| "DTB has no PLIC phandle".to_string())?)
        } else {
            None
        };
        let nodes: Vec<Node> = boundary_nodes
            .iter()
            .map(|spec| {
                let mut node = Node::new(format!("channel@{:x}", spec.base));
                node.set_property(Property::strings(
                    "compatible",
                    &["rhetsim,boundary-channel"],
                ));
                node.set_property(Property::cells(
                    "reg",
                    &address_size_cells(spec.base, spec.size),
                ));
                if let (Some(irq), Some(plic)) = (spec.irq, plic) {
                    node.set_property(Property::cells("interrupt-parent", &[plic]));
                    node.set_property(Property::cells("interrupts", &[irq]));
                }
                node.set_property(Property::string("rhetsim,boundary-id", spec.boundary_id));
                node.set_property(Property::string("rhetsim,side", spec.side));
                node.set_property(Property::string("status", "okay"));
                node
            })
            .collect();
        let parent = match fdt
            .root
            .children
            .iter()
            .position(|child| child.name == "soc")
        {
            Some(index) => &mut fdt.root.children[index],
            None => &mut fdt.root,
        };
        for node in nodes {
            if parent.child(&node.name).is_none() {
                parent.add_child(node);
            }
        }
    }
    if let Some(pci) = pci {
        let plic = plic_phandle(&fdt.root).ok_or_else(|| "DTB has no PLIC phandle".to_string())?;
        let mut node = Node::new(format!("pci@{:x}", pci.ecam_base));
        node.set_property(Property::strings("compatible", &["pci-host-ecam-generic"]));
        node.set_property(Property::string("device_type", "pci"));
        node.set_property(Property::cells("#address-cells", &[3]));
        node.set_property(Property::cells("#size-cells", &[2]));
        node.set_property(Property::cells("#interrupt-cells", &[1]));
        node.set_property(Property::cells(
            "reg",
            &address_size_cells(pci.ecam_base, pci.ecam_size),
        ));
        let last_bus = (pci.ecam_size / 0x10_0000).saturating_sub(1) as u32;
        node.set_property(Property::cells("bus-range", &[0, last_bus]));
        // One 32-bit memory window mapped 1:1 into CPU physical space.
        node.set_property(Property::cells(
            "ranges",
            &[
                0x0200_0000,
                (pci.mmio_base >> 32) as u32,
                pci.mmio_base as u32,
                (pci.mmio_base >> 32) as u32,
                pci.mmio_base as u32,
                (pci.mmio_size >> 32) as u32,
                pci.mmio_size as u32,
            ],
        ));
        node.set_property(Property::cells("interrupt-map-mask", &[0xffff, 0, 0, 7]));
        let mut map = Vec::with_capacity(pci.devices as usize * 4 * 6);
        for port in 0..pci.devices {
            let devfn = (PCI_ROOT_PORT_FIRST_DEV + port * PCI_ROOT_PORT_STRIDE) << 11;
            let irq_base = PCI_INTX_IRQ_BASE + port * PCI_INTX_LINES_PER_PORT;
            for pin in 1..=4u32 {
                map.extend_from_slice(&[devfn, 0, 0, pin, plic, irq_base + pin - 1]);
            }
        }
        node.set_property(Property::cells("interrupt-map", &map));
        if fdt.root.child(&node.name).is_none() {
            fdt.root.add_child(node);
        }
    }
    fdt.to_bytes().map_err(|error| error.to_string())
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    vec![
        (base >> 32) as u32,
        base as u32,
        (size >> 32) as u32,
        size as u32,
    ]
}

fn find_node_with_device_type<'a>(node: &'a mut Node, kind: &str) -> Option<&'a mut Node> {
    if node.string("device_type") == Some(kind) {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = find_node_with_device_type(child, kind) {
            return Some(found);
        }
    }
    None
}

/// Find the SiFive test finisher node (the syscon used by poweroff/reboot).
fn find_test_node(node: &mut Node) -> Option<&mut Node> {
    if node.name.starts_with("test@") {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = find_test_node(child) {
            return Some(found);
        }
    }
    None
}

fn plic_phandle(node: &Node) -> Option<u32> {
    if let Some(compatible) = node.property("compatible") {
        let is_plic = compatible
            .as_strings()
            .is_some_and(|values| values.contains(&"riscv,plic0"))
            || compatible.as_str() == Some("riscv,plic0");
        if is_plic {
            return node
                .cells("phandle")
                .and_then(|cells| cells.first().copied());
        }
    }
    node.children.iter().find_map(plic_phandle)
}

/// Shared timing adapter over a realized unit's `TimingModel` view.
struct UnitTimingModel {
    unit: Arc<Mutex<Box<dyn Unit>>>,
}

impl SharedTimingModel for UnitTimingModel {
    fn next_event_ns(&self) -> Option<u64> {
        let mut guard = self.unit.lock().ok()?;
        guard.timing_model()?.next_event_ns()
    }

    fn advance_ns(&self, now_ns: u64) -> OmniResult<()> {
        let mut guard = self
            .unit
            .lock()
            .map_err(|_| rhetsim_core::error::OmniError::Internal("unit lock poisoned".into()))?;
        match guard.timing_model() {
            Some(model) => model.advance(now_ns),
            None => Ok(()),
        }
    }

    fn timing_kind(&self) -> TimingKind {
        let mut guard = match self.unit.lock() {
            Ok(guard) => guard,
            Err(_) => return TimingKind::Loose,
        };
        guard
            .timing_model()
            .map(|model| model.timing_kind())
            .unwrap_or(TimingKind::Loose)
    }

    fn take_events(&self) -> u32 {
        let mut guard = match self.unit.lock() {
            Ok(guard) => guard,
            Err(_) => return 0,
        };
        guard
            .timing_model()
            .map(|model| model.take_events())
            .unwrap_or(0)
    }
}

/// Metrics/timing view over a realized KPU unit.
pub(crate) struct KpuUnit {
    unit: Arc<Mutex<Box<dyn Unit>>>,
    model_name: &'static str,
}

impl KpuUnit {
    pub(crate) fn from_unit(unit: Arc<Mutex<Box<dyn Unit>>>) -> Result<Self, String> {
        let model_name = {
            let mut guard = unit
                .lock()
                .map_err(|_| "unit registry mutex poisoned".to_string())?;
            if guard.timing_model().is_some() {
                "performance"
            } else {
                "functional"
            }
        };
        Ok(Self { unit, model_name })
    }

    fn metrics(&self) -> Vec<rhetsim_core::metrics::MetricSample> {
        let guard = match self.unit.lock() {
            Ok(guard) => guard,
            Err(_) => return Vec::new(),
        };
        guard
            .metrics_source()
            .map(|source| source.sample_metrics())
            .unwrap_or_default()
    }

    fn metric(&self, name: &str) -> u64 {
        rhetsim_core::metrics::sample(&self.metrics(), name).unwrap_or(0)
    }

    pub(crate) fn jobs(&self) -> u64 {
        self.metric("jobs")
    }

    pub(crate) fn failed_jobs(&self) -> u64 {
        self.metric("failed_jobs")
    }

    pub(crate) fn kpu_steps(&self) -> u64 {
        self.metric("kpu_steps")
    }

    pub(crate) fn model_name(&self) -> &'static str {
        self.model_name
    }

    pub(crate) fn add_timing(&self, timing: &TimingCoordinator) -> OmniResult<()> {
        if self.model_name == "functional" {
            return Ok(());
        }
        let (id, kind) = {
            let guard = self.unit.lock().map_err(|_| {
                rhetsim_core::error::OmniError::Internal("unit lock poisoned".into())
            })?;
            (guard.id().clone(), guard.kind())
        };
        timing.add_model(
            id,
            kind,
            Arc::new(UnitTimingModel {
                unit: Arc::clone(&self.unit),
            }) as Arc<dyn SharedTimingModel>,
        )
    }

    fn pending(&self) -> bool {
        let mut guard = match self.unit.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        guard
            .timing_model()
            .and_then(|model| model.next_event_ns())
            .is_some()
    }

    pub(crate) fn snapshot(&self) -> Option<rhetsim_perf_kpu::PerfSnapshot> {
        if self.model_name == "functional" {
            return None;
        }
        let mut snapshot = rhetsim_perf_kpu::PerfSnapshot::from_metric_samples(&self.metrics())?;
        snapshot.pending = self.pending();
        Some(snapshot)
    }
}

/// Metrics/timing view over a realized AI2D unit.
pub(crate) struct Ai2dUnit {
    unit: Arc<Mutex<Box<dyn Unit>>>,
    model_name: &'static str,
}

impl Ai2dUnit {
    pub(crate) fn from_unit(unit: Arc<Mutex<Box<dyn Unit>>>) -> Result<Self, String> {
        let model_name = {
            let mut guard = unit
                .lock()
                .map_err(|_| "unit registry mutex poisoned".to_string())?;
            if guard.timing_model().is_some() {
                "performance"
            } else {
                "functional"
            }
        };
        Ok(Self { unit, model_name })
    }

    fn metrics(&self) -> Vec<rhetsim_core::metrics::MetricSample> {
        let guard = match self.unit.lock() {
            Ok(guard) => guard,
            Err(_) => return Vec::new(),
        };
        guard
            .metrics_source()
            .map(|source| source.sample_metrics())
            .unwrap_or_default()
    }

    fn metric(&self, name: &str) -> u64 {
        rhetsim_core::metrics::sample(&self.metrics(), name).unwrap_or(0)
    }

    pub(crate) fn jobs(&self) -> u64 {
        self.metric("jobs")
    }

    pub(crate) fn failed_jobs(&self) -> u64 {
        self.metric("failed_jobs")
    }

    fn work(&self) -> rhetsim_accel_ai2d::Ai2dWork {
        rhetsim_accel_ai2d::Ai2dWork {
            jobs: self.metric("jobs"),
            output_pixels: self.metric("output_pixels"),
            pad_pixels: self.metric("pad_pixels"),
            taps: self.metric("taps"),
            src_bytes: self.metric("src_bytes"),
            dst_bytes: self.metric("dst_bytes"),
            dma_reads: self.metric("dma_reads"),
            dma_writes: self.metric("dma_writes"),
        }
    }

    pub(crate) fn model_name(&self) -> &'static str {
        self.model_name
    }

    pub(crate) fn add_timing(&self, timing: &TimingCoordinator) -> OmniResult<()> {
        if self.model_name == "functional" {
            return Ok(());
        }
        let (id, kind) = {
            let guard = self.unit.lock().map_err(|_| {
                rhetsim_core::error::OmniError::Internal("unit lock poisoned".into())
            })?;
            (guard.id().clone(), guard.kind())
        };
        timing.add_model(
            id,
            kind,
            Arc::new(UnitTimingModel {
                unit: Arc::clone(&self.unit),
            }) as Arc<dyn SharedTimingModel>,
        )
    }

    fn pending(&self) -> bool {
        let mut guard = match self.unit.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        guard
            .timing_model()
            .and_then(|model| model.next_event_ns())
            .is_some()
    }

    pub(crate) fn snapshot(&self) -> Option<rhetsim_perf_ai2d::PerfSnapshot> {
        if self.model_name == "functional" {
            return None;
        }
        let mut snapshot = rhetsim_perf_ai2d::PerfSnapshot::from_metric_samples(&self.metrics())?;
        snapshot.pending = self.pending();
        Some(snapshot)
    }

    pub(crate) fn last_duration_ns(&self) -> u64 {
        self.metric("last_duration_ns")
    }
}

/// An active child domain prepared once before the reboot loop.
pub(crate) struct ActiveChildSpec<'a> {
    pub(crate) path: rhetsim_component::DomainPath,
    pub(crate) view: DomainView<'a>,
    pub(crate) boot: rhetsim_manifest::BootDesc,
    pub(crate) scope: ScopeId,
    pub(crate) assets: boot::arch::riscv::child::ChildBootAssets,
    pub(crate) views: Vec<BootBoundaryView>,
}

fn reset_boot_boundaries(boundaries: &mut [Box<dyn Boundary>]) -> Result<(), String> {
    for boundary in boundaries {
        boundary
            .reset()
            .map_err(|error| format!("boundary '{}': {error}", boundary.id()))?;
    }
    Ok(())
}

fn arm_boot_boundaries(boundaries: &mut [Box<dyn Boundary>]) -> Result<(), String> {
    for boundary in boundaries {
        if boundary.state() == BoundaryState::Created {
            boundary
                .arm()
                .map_err(|error| format!("boundary '{}': {error}", boundary.id()))?;
        }
    }
    Ok(())
}

/// Whether the child's dedicated scope is currently executing.
fn child_scope_runs(scopes: &[rhetsim_component::ExecutionScope], id: ScopeId) -> bool {
    scopes
        .iter()
        .find(|scope| scope.id() == id)
        .is_some_and(|scope| scope.is_running())
}

/// Validate an expanded document for multi-domain boot and realize passive
/// child domains. Runs before any firmware/kernel/DTB/initrd read.
fn resolve_opt_path(
    parsed: &ParsedArgs,
    flag: &str,
    manifest_val: Option<&str>,
    manifest_dir: &Path,
) -> Option<String> {
    if let Some(cli_val) = parsed.str(flag) {
        return Some(cli_val);
    }
    manifest_val.map(|name| manifest_dir.join(name).to_string_lossy().into_owned())
}

fn resolve_path(
    parsed: &ParsedArgs,
    flag: &str,
    manifest_val: Option<&str>,
    manifest_dir: &Path,
) -> Result<String, cli::CliError> {
    if let Some(cli_val) = parsed.str(flag) {
        return Ok(cli_val);
    }
    let Some(name) = manifest_val else {
        return Err(cli::CliError::runtime(format!(
            "Missing {flag} in manifest [boot] section and no {flag} CLI override"
        )));
    };
    let p = manifest_dir.join(name);
    Ok(p.to_string_lossy().into_owned())
}

fn read_required(path: &str, label: &str) -> Result<Vec<u8>, cli::CliError> {
    std::fs::read(path)
        .map_err(|e| cli::CliError::runtime(format!("Failed to read {label} at '{path}': {e}")))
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
struct ChildUartInputSpec {
    child: usize,
    at_ticks: u64,
    path: std::path::PathBuf,
}

/// Resolve a child domain name to its active-child index.
fn child_index(children: &[rhetsim_component::DomainPath], domain: &str) -> Option<usize> {
    children.iter().position(|path| path.as_str() == domain)
}

/// Parse repeatable `--child-uart-input-at DOMAIN:MS:PATH` chunks. Input files
/// are read by the caller so parse errors stay separate from read errors.
fn parse_child_uart_inputs(
    parsed: &ParsedArgs,
    timebase_hz: u64,
    children: &[rhetsim_component::DomainPath],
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
fn parse_child_stop_markers(
    parsed: &ParsedArgs,
    children: &[rhetsim_component::DomainPath],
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

/// Whether the tail contains `marker` as a complete line (ignoring `\r`).
fn tail_has_marker_line(tail: &[u8], marker: &[u8]) -> bool {
    tail.split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r".as_slice()).unwrap_or(line) == marker)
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
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut buf = [0u8; 256];
    loop {
        match file.read(&mut buf) {
            Ok(0) => std::thread::sleep(Duration::from_millis(10)),
            Ok(n) => {
                let uart = slot.lock().ok().and_then(|slot| slot.clone());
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
                eprintln!(
                    "rhetsim-cli: warning: --flatten drops the root domain execution binding"
                );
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
        }
    }
}

fn apply_kind_model_override(
    document: &mut ManifestDocument,
    kind: &str,
    model: &str,
    warnings: &mut Vec<String>,
) {
    let mut apply = |id: &str,
                     unit_kind: &str,
                     config: &mut serde_json::Value,
                     fidelity: &mut Option<FidelityRequest>| {
        if unit_kind != kind {
            return;
        }
        if !config.is_object() {
            *config = serde_json::json!({});
        }
        config["model"] = serde_json::Value::String(model.to_string());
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
        }
    }
}

/// Apply CLI boot flags to the expanded manifest before realization.
///
/// The boot path no longer assembles devices itself: flags that used to
/// create devices in the machine builder become manifest units/bus entries
/// and go through the same `ComponentClass`/`Realizer` pipeline as authored
/// manifests and quick presets.
fn apply_boot_overrides(
    expanded: &mut rhetsim_manifest::ExpandedManifest,
    parsed: &ParsedArgs,
    manifest_dir: &Path,
) -> Result<(), cli::CliError> {
    use rhetsim_manifest::manifest::{BusDesc, IrqConnectionDesc, MemTargetDesc};

    let Some(root) = expanded
        .domains
        .iter_mut()
        .find(|domain| domain.parent.is_none())
    else {
        return Ok(());
    };

    // -m override: resize the first root DRAM and its bus mapping.
    if let Some(size) = memory_override_size(parsed)? {
        if let Some(dram) = root
            .units
            .iter_mut()
            .find(|unit| unit.kind == "rhetsim-mem-dram")
        {
            if !dram.config.is_object() {
                dram.config = serde_json::json!({});
            }
            dram.config["size"] = serde_json::json!(size);
            if let Some(config) = dram.config.as_object_mut() {
                config.remove("size_mb");
            }
            let dram_id = dram.id.clone();
            for bus in &mut root.buses {
                if let BusDesc::Mem { targets, .. } = bus {
                    for target in targets {
                        if target.unit == dram_id {
                            target.size = Some(size);
                        }
                    }
                }
            }
        }
    }

    // --sd-image: attach the card image to the root SDHCI unit.
    if let Some(path) = parsed.str("--sd-image") {
        let resolved = Path::new(&path);
        let image = if resolved.is_absolute() {
            resolved.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|error| cli::CliError::runtime(format!("current dir: {error}")))?
                .join(resolved)
        };
        if let Some(sdhci) = root
            .units
            .iter_mut()
            .find(|unit| unit.kind == "rhetsim-io-sdhci")
        {
            if !sdhci.config.is_object() {
                sdhci.config = serde_json::json!({});
            }
            sdhci.config["image"] = serde_json::json!(image.to_string_lossy().into_owned());
        }
    }

    // Helper closures over the root manifest.
    let find_plic = |root: &rhetsim_manifest::DomainDesc| -> Option<String> {
        root.units
            .iter()
            .find(|unit| unit.kind == "rhetsim-intc-plic")
            .map(|unit| unit.id.clone())
    };
    let plic_id = find_plic(root);

    fn ensure_irq_bus(root: &mut rhetsim_manifest::DomainDesc) -> &mut Vec<IrqConnectionDesc> {
        if !root
            .buses
            .iter()
            .any(|bus| matches!(bus, BusDesc::Irq { .. }))
        {
            root.buses.push(BusDesc::Irq {
                id: "plic-irq".to_string(),
                connections: Vec::new(),
            });
        }
        let index = root
            .buses
            .iter()
            .position(|bus| matches!(bus, BusDesc::Irq { .. }))
            .expect("irq bus inserted above");
        match &mut root.buses[index] {
            BusDesc::Irq { connections, .. } => connections,
            _ => unreachable!(),
        }
    }
    let mem_bus_index = root
        .buses
        .iter()
        .position(|bus| matches!(bus, BusDesc::Mem { .. }));
    let add_target = |root: &mut rhetsim_manifest::DomainDesc, unit: &str, base: u64, size: u64| {
        let index = root
            .buses
            .iter()
            .position(|bus| matches!(bus, BusDesc::Mem { .. }));
        if let Some(index) = index {
            if let BusDesc::Mem { targets, .. } = &mut root.buses[index] {
                targets.push(MemTargetDesc {
                    unit: unit.to_string(),
                    base,
                    size: Some(size),
                    visible_to: None,
                });
            }
        }
    };
    let _ = mem_bus_index;

    // Normalize manifest-declared virtio-blk units authored against the old
    // in-tree layout: accept `disk`, strip legacy placement keys and fill in
    // missing bus target / PLIC IRQ connection defaults.
    let mut legacy_blk_targets = Vec::new();
    let mut legacy_blk_irqs = Vec::new();
    let mut blk_index = 0usize;
    for unit in root.units.iter_mut() {
        if unit.kind != "rhetsim-io-virtio-blk" {
            continue;
        }
        let index = blk_index;
        blk_index += 1;
        let mut base = VIRTIO_MMIO_FIRST_BASE + index as u64 * VIRTIO_MMIO_SIZE;
        let mut irq = VIRTIO_MMIO_FIRST_IRQ + index as u32;
        let mut window_size = VIRTIO_MMIO_SIZE;
        if !unit.config.is_object() {
            unit.config = serde_json::json!({});
        }
        if let Some(object) = unit.config.as_object_mut() {
            if !object.contains_key("path") {
                if let Some(disk) = object.remove("disk") {
                    object.insert("path".to_string(), disk);
                }
            }
            if let Some(value) = object.remove("base").and_then(|v| v.as_u64()) {
                base = value;
            }
            if let Some(value) = object.remove("irq").and_then(|v| v.as_u64()) {
                irq = value as u32;
            }
            if let Some(value) = object.remove("size").and_then(|v| v.as_u64()) {
                if object.get("backend").and_then(|v| v.as_str()) == Some("memory") {
                    object.insert("size".to_string(), serde_json::json!(value));
                } else if value != 0 {
                    window_size = value;
                }
            }
        }
        let has_target = root.buses.iter().any(|bus| match bus {
            BusDesc::Mem { targets, .. } => targets.iter().any(|target| target.unit == unit.id),
            _ => false,
        });
        if !has_target {
            legacy_blk_targets.push((unit.id.clone(), base, window_size));
        }
        let has_irq = root.buses.iter().any(|bus| match bus {
            BusDesc::Irq { connections, .. } => connections
                .iter()
                .any(|connection| connection.from == unit.id),
            _ => false,
        });
        if !has_irq && plic_id.is_some() {
            legacy_blk_irqs.push((unit.id.clone(), irq));
        }
    }
    for (id, base, size) in legacy_blk_targets {
        add_target(root, &id, base, size);
    }
    if let Some(plic) = plic_id.clone() {
        let connections = ensure_irq_bus(root);
        for (id, irq) in legacy_blk_irqs {
            connections.push(IrqConnectionDesc {
                from: id,
                to: plic.clone(),
                port: Some("irq".to_string()),
                irq: Some(irq),
            });
        }
    }

    // Legacy --virtio-blk fallback: only materialize units when the manifest
    // does not already declare virtio-blk devices.
    let cli_disks = parsed.str_all("--virtio-blk");
    let has_virtio_blk = root
        .units
        .iter()
        .any(|unit| unit.kind == "rhetsim-io-virtio-blk");
    if !cli_disks.is_empty() && !has_virtio_blk {
        let mut base = VIRTIO_MMIO_FIRST_BASE;
        let mut irq = VIRTIO_MMIO_FIRST_IRQ;
        let existing: Vec<(String, u32)> = root
            .units
            .iter()
            .filter(|unit| {
                unit.kind == "rhetsim-io-virtio-blk" || unit.kind == "rhetsim-io-virtio-net"
            })
            .map(|unit| (unit.id.clone(), 0))
            .collect();
        for (unit_id, _) in &existing {
            if let Some(b) = root.buses.iter().find_map(|bus| match bus {
                BusDesc::Mem { targets, .. } => targets
                    .iter()
                    .find(|target| &target.unit == unit_id)
                    .map(|target| target.base + target.size.unwrap_or(0x1000)),
                _ => None,
            }) {
                base = base.max(b);
            }
        }
        if let Some(plic) = plic_id.clone() {
            let connections = ensure_irq_bus(root);
            for connection in connections.iter() {
                if let Some(line) = connection.irq {
                    irq = irq.max(line + 1);
                }
            }
            for (index, disk) in cli_disks.iter().enumerate() {
                let id = format!("virtio-blk{index}");
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: "rhetsim-io-virtio-blk".to_string(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({
                        "backend": "file",
                        "path": disk,
                    }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                add_target(
                    root,
                    &id,
                    base + index as u64 * VIRTIO_MMIO_SIZE,
                    VIRTIO_MMIO_SIZE,
                );
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic.clone(),
                    port: Some("irq".to_string()),
                    irq: Some(irq + index as u32),
                });
            }
            let _ = base;
        }
    }

    // --virtio-net: materialize a virtio-mmio NIC unit when requested.
    let net_backend = parsed.str("--net-backend");
    if parsed.flag("--virtio-net") {
        let spec = net_backend.as_deref().unwrap_or("user");
        if NetBackendKind::parse(spec).is_none() {
            return Err(cli::CliError::usage(format!(
                "unknown --net-backend '{spec}' (expected null, loopback, user/slirp, \
                 socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])"
            )));
        }
        if !root
            .units
            .iter()
            .any(|unit| unit.kind == "rhetsim-io-virtio-net")
        {
            let mut base = VIRTIO_MMIO_FIRST_BASE;
            let mut irq = VIRTIO_MMIO_FIRST_IRQ;
            for bus in &root.buses {
                if let BusDesc::Mem { targets, .. } = bus {
                    for target in targets {
                        if let Some(unit) = root.units.iter().find(|unit| {
                            unit.id == target.unit && unit.kind.starts_with("rhetsim-io-virtio-")
                        }) {
                            let _ = unit;
                            base = base.max(target.base + target.size.unwrap_or(VIRTIO_MMIO_SIZE));
                        }
                    }
                }
                if let BusDesc::Irq { connections, .. } = bus {
                    for connection in connections {
                        if let Some(line) = connection.irq {
                            irq = irq.max(line + 1);
                        }
                    }
                }
            }
            if let Some(plic) = plic_id.clone() {
                let id = "virtio-net0".to_string();
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: "rhetsim-io-virtio-net".to_string(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({ "backend": spec }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                add_target(root, &id, base, VIRTIO_MMIO_SIZE);
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic,
                    port: Some("irq".to_string()),
                    irq: Some(irq),
                });
            }
        }
    } else if net_backend.is_some() {
        return Err(cli::CliError::usage("--net-backend requires --virtio-net"));
    }

    // PCI functions and hotplug slots share one PCI host bridge unit.
    let pci_blk_disks = parsed.str_all("--pci-virtio-blk");
    let pci_net = parsed.flag("--pci-virtio-net");
    let pci_net_backend = parsed
        .str("--pci-net-backend")
        .or_else(|| net_backend.clone());
    if !pci_net && parsed.str("--pci-net-backend").is_some() {
        return Err(cli::CliError::usage(
            "--pci-net-backend requires --pci-virtio-net",
        ));
    }
    let pci_net_spec = if pci_net {
        let spec = pci_net_backend.as_deref().unwrap_or("user");
        if NetBackendKind::parse(spec).is_none() {
            return Err(cli::CliError::usage(format!(
                "unknown --pci-net-backend '{spec}' (expected null, loopback, user/slirp, \
                 socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])"
            )));
        }
        Some(spec.to_string())
    } else {
        None
    };
    if !pci_blk_disks.is_empty() || pci_net_spec.is_some() || !expanded.slots.is_empty() {
        let host_id = root
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-bus-pci")
            .map(|unit| unit.id.clone());
        let host_id = match host_id {
            Some(id) => id,
            None => {
                let id = "pci0".to_string();
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: "rhetsim-bus-pci".to_string(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({}),
                    execution: None,
                    depends_on: Vec::new(),
                });
                // One host target covers ECAM + MMIO windows (defaults:
                // 0x3000_0000..0x8000_0000).
                add_target(
                    root,
                    &id,
                    PCI_ECAM_BASE,
                    PCI_MMIO_BASE + PCI_MMIO_SIZE - PCI_ECAM_BASE,
                );
                id
            }
        };
        if let Some(plic) = plic_id.clone() {
            let mut port_index = 0usize;
            for (index, disk) in pci_blk_disks.iter().enumerate() {
                let id = format!("pci-virtio-blk{index}");
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: "rhetsim-io-virtio-blk-pci".to_string(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({
                        "host": host_id,
                        "backend": "file",
                        "path": disk,
                    }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic.clone(),
                    port: Some("irq".to_string()),
                    irq: Some(PCI_INTX_IRQ_BASE + port_index as u32 * PCI_INTX_LINES_PER_PORT),
                });
                port_index += 1;
            }
            if let Some(spec) = pci_net_spec {
                let id = "pci-virtio-net0".to_string();
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: "rhetsim-io-virtio-net-pci".to_string(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({
                        "host": host_id,
                        "backend": spec,
                    }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic,
                    port: Some("irq".to_string()),
                    irq: Some(PCI_INTX_IRQ_BASE + port_index as u32 * PCI_INTX_LINES_PER_PORT),
                });
            }
        }
    }

    let _ = manifest_dir;
    Ok(())
}

fn expand_document(
    document: &ManifestDocument,
) -> Result<rhetsim_manifest::ExpandedManifest, String> {
    let catalog = catalog()?;
    document
        .to_expanded_with_catalog(&catalog)
        .map_err(|error| error.to_string())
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

fn parse_checker(value: &str) -> Option<CheckerMode> {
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

pub(crate) fn cfg_u64(config: &serde_json::Value, key: &str, default: u64) -> u64 {
    config.get(key).and_then(|v| v.as_u64()).unwrap_or(default)
}

pub(crate) fn cfg_bool(config: &serde_json::Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn model_guarantees_text(guarantees: &rhetsim_component::class::ModelGuarantees) -> String {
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

#[allow(dead_code)]
fn cfg_str<'a>(config: &'a serde_json::Value, key: &str, default: &'a str) -> &'a str {
    config.get(key).and_then(|v| v.as_str()).unwrap_or(default)
}

pub(crate) fn cfg_usize(config: &serde_json::Value, key: &str, default: usize) -> usize {
    config
        .get(key)
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(default)
}

// ── Raw terminal mode ─────────────────────────────────────────

struct RawTermGuard {
    orig: libc::termios,
}

impl RawTermGuard {
    fn enter() -> Self {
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
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig);
        }
    }
}

#[cfg(test)]
mod options_tests {
    use super::options_generated;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn usage_lists_sections_and_user_options() {
        let text = options_generated::usage_text();
        assert!(text.starts_with("Usage:"));
        for needle in [
            "General options:",
            "Boot and machine:",
            "Devices and networking:",
            "Debug and trace:",
            "Fidelity and performance:",
            "Platform devices:",
            "x86 and heterogeneous:",
            "Quick mode:",
            "--help-all",
            "--version",
            "--list-machines",
            "--list-units",
            "--print-models",
            "--json",
            "--schema",
            "--kpu-model <model>",
            "-machine <name>",
            "-nographic",
            "--batch",
        ] {
            assert!(text.contains(needle), "usage is missing {needle:?}");
        }
        for hidden in [
            "Test hooks:",
            "Manifest inspection:",
            "--dump-mem",
            "--child-stop-marker",
            "--print-expanded",
            "--dev-monitor",
        ] {
            assert!(!text.contains(hidden), "user help leaks {hidden:?}");
        }
    }

    #[test]
    fn help_all_and_topic_help_filter_by_audience() {
        let all = options_generated::help_text(true, None).expect("help all");
        for needle in [
            "Manifest inspection:",
            "--print-expanded",
            "--list-domains",
            "--dev-monitor",
        ] {
            assert!(all.contains(needle), "help-all is missing {needle:?}");
        }
        for hidden in [
            "Test hooks:",
            "--dump-mem <addr:len>",
            "--child-uart-input-at <domain>:<ms>:<path>",
            "--child-stop-marker <domain>:<marker>",
            "--k230-media-frames <N>",
            "--report-json <path>",
        ] {
            assert!(!all.contains(hidden), "CLI help-all leaks {hidden:?}");
        }
        let boot = options_generated::help_text(false, Some("boot")).expect("boot help");
        assert!(boot.starts_with("Usage:"));
        assert!(boot.contains("Boot and machine:"));
        assert!(boot.contains("-machine <name>"));
        assert!(!boot.contains("Devices and networking:"));
        assert!(!boot.contains("Test hooks:"));
        let error = options_generated::help_text(false, Some("test"))
            .expect_err("test topic is not available to the CLI");
        assert!(error.contains("unknown help topic 'test'"), "{error}");
        let error = options_generated::help_text(true, Some("test"))
            .expect_err("CLI help-all has no test section");
        assert!(error.contains("unknown help topic 'test'"), "{error}");
        let inspection =
            options_generated::help_text(true, Some("inspection")).expect("inspection topic");
        assert!(inspection.contains("--print-expanded"));
        let error =
            options_generated::help_text(false, Some("bogus")).expect_err("unknown help topic");
        assert!(error.contains("bogus"), "{error}");
        let test = options_generated::help_text_for("rhetsim-test", true, Some("test"))
            .expect("test driver topic help");
        assert!(test.contains("--dump-mem <addr:len>"));
    }

    #[test]
    fn binary_scoped_options_and_help_filter_by_binary() {
        use super::options_generated;
        let cli =
            options_generated::help_text_for("rhetsim-cli", false, None).expect("cli user help");
        assert!(cli.contains("--list-machines"));
        assert!(!cli.contains("--report-json"));
        assert!(!cli.contains("Test frontend:"));

        let test = options_generated::help_text_for("rhetsim-test", true, None).expect("test help");
        assert!(test.contains("rhetsim-test run <scenario|manifest>"));
        assert!(test.contains("--report-json <path>"));
        assert!(test.contains("--report-md <path>"));
        assert!(test.contains("--child-stop-marker <domain>:<marker>"));
        assert!(test.contains("Exit codes: 0 pass, 1 fail/runtime, 2 usage, 3 skip/partial"));
        assert!(test.contains("Test frontend:"));
        assert!(!test.contains("Use 'rhetsim-cli"));
        assert!(!cli.contains("--report-json"));
        for needle in [
            "--child-stop-marker <domain>:<marker>",
            "--dump-mem <addr:len>",
            "--media-frames <N>",
            "--kpu-perf-report <dir>",
            "--no-init-early-stop",
        ] {
            assert!(test.contains(needle), "test help is missing {needle:?}");
            assert!(!cli.contains(needle), "CLI help leaked {needle:?}");
        }

        let report = args(&["rhetsim-cli", "--report-json", "out.json"]);
        let error = options_generated::validate_args_for("rhetsim-cli", &report)
            .expect_err("CLI accepted report option");
        assert!(error.contains("--report-json"), "{error}");
        options_generated::validate_args_for(
            "rhetsim-test",
            &args(&["rhetsim-test", "--report-json", "out.json"]),
        )
        .expect("test binary rejected report option");
        let error = options_generated::validate_args_for(
            "rhetsim-cli",
            &args(&["rhetsim-cli", "--child-stop-marker", "dpu0:OK"]),
        )
        .expect_err("CLI accepted test-driver flag");
        assert!(error.contains("--child-stop-marker"), "{error}");
        options_generated::validate_args_for(
            "rhetsim-test",
            &args(&["rhetsim-test", "--child-stop-marker", "dpu0:OK"]),
        )
        .expect("test binary rejected test flag");

        assert!(options_generated::is_quick_flag_for(
            "rhetsim-test",
            "-machine"
        ));
        assert!(options_generated::is_quick_flag_for(
            "rhetsim-cli",
            "-machine"
        ));
        assert!(options_generated::version_text_for("rhetsim-test").starts_with("rhetsim-test "));
        assert!(options_generated::version_text_for("rhetsim-cli").starts_with("rhetsim-cli "));
    }

    #[test]
    fn version_text_carries_version_commit_and_pin() {
        let text = options_generated::version_text();
        assert!(text.starts_with(&format!("rhetsim-cli {}", options_generated::VERSION)));
        assert!(text.contains("build commit: "));
        assert!(text.contains("simulator pin: "));
    }

    #[test]
    fn nographic_keeps_historical_non_interactive_semantics() {
        let parse = |items: &[&str]| super::cli::args::ParsedArgs::parse(&args(items)).unwrap();
        assert!(super::interactive_enabled(&parse(&[
            "rhetsim-cli",
            "m.toml"
        ])));
        assert!(!super::interactive_enabled(&parse(&[
            "rhetsim-cli",
            "m.toml",
            "--batch"
        ])));
        assert!(!super::interactive_enabled(&parse(&[
            "rhetsim-cli",
            "-machine",
            "virt",
            "-nographic"
        ])));
        assert!(super::interactive_enabled(&parse(&[
            "rhetsim-cli",
            "-machine",
            "virt"
        ])));
    }

    #[test]
    fn run_context_defaults_follow_terminal_and_explicit_flags() {
        let parse = |items: &[&str]| super::cli::args::ParsedArgs::parse(&args(items)).unwrap();

        let pipe = super::RunContext::for_run(&parse(&["rhetsim", "run", "demo"]), false, None);
        assert!(pipe.auto_batch);
        assert!(!pipe.auto_monitor);

        let tty = super::RunContext::for_run(&parse(&["rhetsim", "run", "demo"]), true, None);
        assert!(!tty.auto_batch);
        assert!(tty.auto_monitor);

        let batch =
            super::RunContext::for_run(&parse(&["rhetsim", "run", "demo", "--batch"]), true, None);
        assert!(!batch.auto_batch);
        assert!(!batch.auto_monitor);

        let nographic = super::RunContext::for_run(
            &parse(&["rhetsim", "run", "demo", "-nographic"]),
            false,
            None,
        );
        assert!(!nographic.auto_batch);
        assert!(!nographic.auto_monitor);

        let monitor = super::RunContext::for_run(
            &parse(&["rhetsim", "run", "demo", "--monitor", "stdio"]),
            false,
            None,
        );
        assert!(!monitor.auto_batch);
        assert!(!monitor.auto_monitor);
    }

    #[test]
    fn unknown_options_are_rejected() {
        let error = options_generated::validate_args(&args(&["rhetsim-cli", "--bogus"]))
            .expect_err("unknown option accepted");
        assert!(error.contains("--bogus"), "{error}");
        let error =
            options_generated::validate_args(&args(&["rhetsim-cli", "--kernel=Image", "-x"]))
                .expect_err("unknown short option accepted");
        assert!(error.contains("-x"), "{error}");
    }

    #[test]
    fn known_manifest_and_quick_options_are_accepted() {
        for command in [
            &[
                "rhetsim-cli",
                "manifest.toml",
                "--kernel",
                "Image",
                "--initrd",
                "initramfs.cpio",
                "--no-jit",
                "--uart-log",
                "uart.log",
            ][..],
            &[
                "rhetsim-cli",
                "-machine",
                "virt",
                "-cpu",
                "rv64imac",
                "-m",
                "64M",
                "-smp",
                "2",
                "-kernel",
                "Image",
                "-nographic",
                "--time",
                "1000",
            ][..],
        ] {
            options_generated::validate_args(&args(command)).expect("known options rejected");
        }
        options_generated::validate_args_for(
            "rhetsim-test",
            &args(&[
                "rhetsim-test",
                "--k230-kpu-model",
                "performance",
                "--k230-pipeline-frames",
                "3",
                "--dump-mem-bin",
                "0x14000000:0x1000:/tmp/out.bin",
            ]),
        )
        .expect("test options rejected");
        let error = options_generated::validate_args(&args(&[
            "rhetsim-cli",
            "--k230-pipeline-frames",
            "3",
        ]))
        .expect_err("CLI accepted test option");
        assert!(error.contains("--k230-pipeline-frames"), "{error}");
    }

    #[test]
    fn quick_detection_comes_from_the_generated_table() {
        for flag in ["-machine", "--machine", "-m", "--memory", "--max-reboots"] {
            assert!(
                options_generated::is_quick_flag(flag),
                "{flag} should select quick mode"
            );
        }
        for flag in ["--steps", "--k230-kpu-model", "--bogus"] {
            assert!(
                !options_generated::is_quick_flag(flag),
                "{flag} should not select quick mode"
            );
        }
    }

    #[test]
    fn parsed_args_use_first_occurrence_and_aliases() {
        let parsed = super::cli::args::ParsedArgs::parse(&args(&[
            "rhetsim-cli",
            "manifest.toml",
            "--kernel",
            "first",
            "-kernel",
            "second",
            "--no-jit",
        ]))
        .expect("parse");
        assert_eq!(parsed.str("--kernel").as_deref(), Some("first"));
        assert!(parsed.flag("--no-jit"));
        assert_eq!(
            parsed.positionals().first().map(String::as_str),
            Some("manifest.toml")
        );
    }

    #[test]
    fn parsed_args_support_inline_and_repeatable_values() {
        let parsed = super::cli::args::ParsedArgs::parse(&args(&[
            "rhetsim-cli",
            "--manifest-out=a.toml",
            "--manifest-out",
            "b.toml",
            "--virtio-blk",
            "disk.raw",
        ]))
        .expect("parse");
        assert_eq!(parsed.str_all("--manifest-out"), vec!["a.toml", "b.toml"]);
        assert_eq!(parsed.str("--manifest-out").as_deref(), Some("a.toml"));
        assert_eq!(parsed.str_last("--manifest-out").as_deref(), Some("b.toml"));
        assert_eq!(parsed.str_all("--virtio-blk"), vec!["disk.raw"]);
    }

    #[test]
    fn child_input_specs_resolve_domains_and_times() {
        let parsed = super::cli::args::ParsedArgs::parse_for(
            super::cli::Binary::Test,
            &args(&[
                "rhetsim-test",
                "--child-uart-input-at",
                "dpu0:1500:/tmp/a:b.txt",
                "--child-uart-input-at=dpu1:2500:/tmp/c.txt",
            ]),
        )
        .expect("parse");
        let children = vec![
            rhetsim_component::DomainPath::new("dpu0"),
            rhetsim_component::DomainPath::new("dpu1"),
        ];
        let specs = super::parse_child_uart_inputs(&parsed, 10_000_000, &children)
            .expect("child input specs");
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].child, 0);
        assert_eq!(specs[0].at_ticks, 15_000_000);
        assert_eq!(specs[0].path, std::path::PathBuf::from("/tmp/a:b.txt"));
        assert_eq!(specs[1].child, 1);
        assert_eq!(specs[1].at_ticks, 25_000_000);
    }

    #[test]
    fn child_input_specs_reject_bad_specs() {
        let children = vec![rhetsim_component::DomainPath::new("dpu0")];
        for (spec, needle) in [
            ("dpu0:not-a-number:/tmp/x", "invalid child input delay"),
            ("dpu0:/tmp/x", "want DOMAIN:MS:PATH"),
            ("ghost:100:/tmp/x", "not an active child"),
        ] {
            let parsed = super::cli::args::ParsedArgs::parse_for(
                super::cli::Binary::Test,
                &args(&["rhetsim-test", "--child-uart-input-at", spec]),
            )
            .expect("parse");
            let error = super::parse_child_uart_inputs(&parsed, 10_000_000, &children)
                .expect_err("bad child input accepted");
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn child_stop_markers_parse_and_validate() {
        let children = vec![rhetsim_component::DomainPath::new("dpu0")];
        let parsed = super::cli::args::ParsedArgs::parse_for(
            super::cli::Binary::Test,
            &args(&["rhetsim-test", "--child-stop-marker", "dpu0:CHILD:OK"]),
        )
        .expect("parse");
        let markers = super::parse_child_stop_markers(&parsed, &children).expect("markers");
        assert_eq!(markers, vec![(0, b"CHILD:OK".to_vec())]);
        for (spec, needle) in [
            ("dpu0:", "empty marker"),
            ("dpu0", "want DOMAIN:MARKER"),
            ("ghost:MARK", "not an active child"),
        ] {
            let parsed = super::cli::args::ParsedArgs::parse_for(
                super::cli::Binary::Test,
                &args(&["rhetsim-test", "--child-stop-marker", spec]),
            )
            .expect("parse");
            let error = super::parse_child_stop_markers(&parsed, &children)
                .expect_err("bad stop marker accepted");
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn slot_action_specs_parse_and_validate() {
        let slots = vec![rhetsim_hotplug::SlotSpec {
            id: "slot0".to_string(),
            template: "virtio".to_string(),
            domain: Some("root".to_string()),
            bdf: Some(rhetsim_hotplug::SlotBdf {
                bus: 1,
                device: 0,
                function: 0,
            }),
            intx: Some(32),
            window: Some(rhetsim_hotplug::SlotWindow {
                base: 0x4000_0000,
                size: 0x40_0000,
            }),
            initial_presence: false,
            initial_power: rhetsim_hotplug::SlotPowerState::Off,
            guest_requests: true,
        }];
        let parsed = super::cli::args::ParsedArgs::parse_for(
            super::cli::Binary::Test,
            &args(&[
                "rhetsim-test",
                "--slot-action-at",
                "9000:slot0:plug",
                "--slot-action-at",
                "15000:slot0:power-off",
                "--slot-action-at",
                "21000:slot0:power-on",
            ]),
        )
        .expect("parse");
        let actions = super::boot::hotplug::parse_slot_actions(&parsed, 10_000_000, &slots)
            .expect("slot actions");
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0].at_ticks, 90_000_000);
        assert_eq!(actions[0].slot, "slot0");
        assert_eq!(actions[0].request_id, 1);
        assert_eq!(actions[1].action, rhetsim_hotplug::SlotAction::PowerOff);
        assert_eq!(actions[2].action, rhetsim_hotplug::SlotAction::PowerOn);

        for (spec, needle) in [
            ("9000:slot0", "want MS:SLOT:ACTION"),
            ("not-a-time:slot0:plug", "invalid delay"),
            ("9000:missing:plug", "unknown slot"),
            ("9000:slot0:bogus", "invalid slot action"),
        ] {
            let parsed = super::cli::args::ParsedArgs::parse_for(
                super::cli::Binary::Test,
                &args(&["rhetsim-test", "--slot-action-at", spec]),
            )
            .expect("parse");
            let error = super::boot::hotplug::parse_slot_actions(&parsed, 10_000_000, &slots)
                .expect_err("bad slot action accepted");
            assert!(error.to_string().contains(needle), "{error}");
        }

        let error = super::cli::args::ParsedArgs::parse_for(
            super::cli::Binary::Cli,
            &args(&["rhetsim-cli", "--slot-action-at", "9000:slot0:plug"]),
        )
        .expect_err("CLI accepted test-only option");
        assert!(error.contains("--slot-action-at"), "{error}");
    }

    #[test]
    fn marker_matching_requires_a_complete_line() {
        assert!(!super::tail_has_marker_line(
            b"~ # echo CHILD_OK\r\n",
            b"CHILD_OK"
        ));
        assert!(super::tail_has_marker_line(
            b"boot\r\nCHILD_OK\r\n",
            b"CHILD_OK"
        ));
        assert!(super::tail_has_marker_line(b"CHILD_OK", b"CHILD_OK"));
        assert!(!super::tail_has_marker_line(b"CHILD_O", b"CHILD_OK"));
    }

    #[test]
    fn parsed_args_parse_numbers_and_addresses() {
        let parsed = super::cli::args::ParsedArgs::parse(&args(&[
            "rhetsim-cli",
            "--steps=5",
            "--big-core-addr",
            "0x200000",
            "--kernel-addr",
            "4096",
        ]))
        .expect("parse");
        assert_eq!(parsed.num("--steps", 1), 5);
        assert_eq!(parsed.num("--run-time", 10), 10);
        assert_eq!(parsed.num("--time", 10), 10);
        let alias = super::cli::args::ParsedArgs::parse(&args(&["rhetsim-cli", "--time", "25"]))
            .expect("parse alias");
        assert_eq!(alias.num("--run-time", 10), 25);
        assert_eq!(alias.num("--time", 10), 25);
        assert!(alias.flag("--run-time"));
        assert!(alias.flag("--time"));
        let canonical =
            super::cli::args::ParsedArgs::parse(&args(&["rhetsim-cli", "--run-time", "30"]))
                .expect("parse canonical");
        assert_eq!(canonical.num("--time", 10), 30);
        assert_eq!(
            parsed.addr_checked("--big-core-addr", 0).unwrap(),
            0x20_0000
        );
        assert_eq!(parsed.addr_checked("--kernel-addr", 0).unwrap(), 4096);
        assert_eq!(parsed.addr_checked("--dtb-addr", 7).unwrap(), 7);
    }

    #[test]
    fn parsed_numeric_helpers_reject_malformed_values_as_usage() {
        let parsed = super::cli::args::ParsedArgs::parse(&args(&[
            "rhetsim-cli",
            "--run-time",
            "slow",
            "--steps=1x",
        ]))
        .expect("parse");
        let error = parsed
            .num_checked("--steps", 1)
            .expect_err("bad steps accepted");
        assert_eq!(error.exit_code(), 2);
        assert!(
            error.message().contains("invalid number '1x' for --steps"),
            "{error}"
        );
        let error = parsed
            .opt_num_checked("--run-time")
            .expect_err("bad run-time accepted");
        assert_eq!(error.exit_code(), 2);
        assert!(
            error
                .message()
                .contains("invalid number 'slow' for --run-time"),
            "{error}"
        );
    }

    #[test]
    fn time_budget_resolution_preserves_defaults_aliases_and_modes() {
        use rhetsim_control::ScenarioRunDefaults;

        let parse = |extra: &[&str]| {
            let mut argv = vec!["rhetsim-cli", "manifest.toml"];
            argv.extend_from_slice(extra);
            super::cli::args::ParsedArgs::parse(&args(&argv)).expect("parse")
        };

        let defaults = parse(&[]);
        let manifest = super::resolve_time_budget(&defaults, 10_000, 1_000_000, None, false)
            .expect("default manifest budget");
        assert_eq!(manifest.run_time_ns, 10_000);
        assert_eq!(manifest.quantum_ns, 1_000_000);
        assert_eq!(manifest.monitor_time_limit, None);

        let bzimage =
            super::resolve_time_budget(&defaults, 10_000_000_000, 100_000_000, None, true)
                .expect("default bzImage budget");
        assert_eq!(bzimage.run_time_ns, 10_000_000_000);
        assert_eq!(bzimage.quantum_ns, 100_000_000);
        assert_eq!(bzimage.monitor_time_limit, None);

        for flag in ["--run-time", "--time"] {
            let parsed = parse(&[flag, "1234", "--quantum", "56"]);
            let budget = super::resolve_time_budget(&parsed, 10_000, 1_000_000, None, false)
                .expect("explicit budget");
            assert_eq!(budget.run_time_ns, 1234, "{flag}");
            assert_eq!(budget.quantum_ns, 56, "{flag}");
            assert_eq!(budget.monitor_time_limit, Some(1234), "{flag}");
        }

        let scenario = ScenarioRunDefaults {
            run_time_ns: Some(777),
            quantum_ns: Some(88),
            max_reboots: Some(2),
        };
        let parsed = parse(&["--run-time", "4321"]);
        let budget = super::resolve_time_budget(&parsed, 10_000, 1_000_000, Some(&scenario), false)
            .expect("scenario plus CLI budget");
        assert_eq!(budget.run_time_ns, 4321);
        assert_eq!(budget.quantum_ns, 88);
        assert_eq!(budget.monitor_time_limit, Some(4321));

        let parsed = parse(&["--boot-timeout", "3"]);
        let budget = super::resolve_time_budget(&parsed, 10_000, 1_000_000, None, true)
            .expect("x86 boot timeout");
        assert_eq!(budget.run_time_ns, 3_000_000_000);
        assert_eq!(budget.monitor_time_limit, Some(3_000_000_000));
    }

    #[test]
    fn time_budget_resolution_rejects_conflicts_and_wrong_mode() {
        let parse = |extra: &[&str]| {
            let mut argv = vec!["rhetsim-cli", "manifest.toml"];
            argv.extend_from_slice(extra);
            super::cli::args::ParsedArgs::parse(&args(&argv)).expect("parse")
        };
        let conflict = super::resolve_time_budget(
            &parse(&["--run-time", "10", "--boot-timeout", "1"]),
            10_000,
            1_000_000,
            None,
            true,
        )
        .expect_err("conflict accepted");
        assert_eq!(conflict.exit_code(), 2);
        assert!(
            conflict.message().contains("cannot be combined"),
            "{conflict}"
        );

        let wrong_mode = super::resolve_time_budget(
            &parse(&["--boot-timeout", "1"]),
            10_000,
            1_000_000,
            None,
            false,
        )
        .expect_err("non-x86 boot-timeout accepted");
        assert_eq!(wrong_mode.exit_code(), 2);
        assert!(
            wrong_mode.message().contains("KVM platform"),
            "{wrong_mode}"
        );

        let invalid = super::resolve_time_budget(
            &parse(&["--run-time", "later"]),
            10_000,
            1_000_000,
            None,
            false,
        )
        .expect_err("invalid run-time accepted");
        assert_eq!(invalid.exit_code(), 2);
    }

    #[test]
    fn parsed_args_reject_unknown_missing_and_flag_values() {
        let error = super::cli::args::ParsedArgs::parse(&args(&["rhetsim-cli", "--bogus"]))
            .expect_err("unknown option accepted");
        assert!(error.contains("--bogus"), "{error}");
        let error = super::cli::args::ParsedArgs::parse(&args(&["rhetsim-cli", "--kernel"]))
            .expect_err("missing value accepted");
        assert!(error.contains("--kernel"), "{error}");
        let error = super::cli::args::ParsedArgs::parse(&args(&["rhetsim-cli", "--no-jit=true"]))
            .expect_err("flag value accepted");
        assert!(error.contains("--no-jit"), "{error}");
    }
}

#[cfg(test)]
mod boot_plan_tests {
    use super::*;
    use rhetsim_component::BoundarySideId;
    use rhetsim_manifest::ExpandedManifest;

    const ROOT_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []
"#;

    fn manifest_of(child: &str) -> ExpandedManifest {
        let text = format!(
            r#"
schema_version = 2
name = "plan"

[[domains]]
id = "root"
{ROOT_UNITS}
{child}
"#
        );
        let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
        let ManifestDocument::Expanded(expanded) = loaded.document else {
            panic!("expected expanded manifest");
        };
        expanded
    }

    fn plan_error(expanded: &ExpandedManifest) -> String {
        match boot_plan(expanded, Path::new("")) {
            Ok(_) => panic!("boot plan unexpectedly succeeded"),
            Err(error) => error,
        }
    }

    #[test]
    fn single_domain_root_plan_has_no_children() {
        let expanded = manifest_of("");
        let plan = boot_plan(&expanded, Path::new("")).expect("single-domain plan");
        assert!(plan.root.path().is_root());
        assert!(plan.child_views.is_empty());
        assert!(plan.children.domains.is_empty());
    }

    #[test]
    fn passive_child_is_realized() {
        let expanded = manifest_of(
            r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#,
        );
        let plan = boot_plan(&expanded, Path::new("")).expect("passive child plan");
        assert_eq!(plan.child_views.len(), 1);
        assert_eq!(plan.children.domains.len(), 1);
        assert_eq!(plan.children.domains[0].path.as_str(), "dpu0");
    }

    const EM1_DOMAINS: &str = r#"
[[domains]]
id = "little"
parent = "root"
execution = { local = "deterministic" }

[domains.boot]
firmware = "fw_jump.bin"
firmware_addr = 0x80000000
kernel = "Image"
kernel_addr = 0x80200000
initrd = "initramfs.cpio"
dtb = "k230.dtb"

[[domains]]
id = "big"
parent = "root"
execution = { local = "deterministic" }

[domains.boot]
firmware = "big-core-fw_payload.bin"
firmware_addr = 0x200000

[[boundaries]]
id = "ipcm0"
kind = "channel"
declarative = true

[[boundaries.sides]]
domain = "little"

[[boundaries.sides]]
domain = "big"

[[power_grants]]
boundary = "ipcm0"
side = "a"
target = "big"
actions = ["off", "on"]
"#;

    #[test]
    fn em1_fold_boots_root_from_little_and_keeps_passive_domains() {
        let text = format!(
            r#"
schema_version = 2
name = "em1"

[[domains]]
id = "root"
{ROOT_UNITS}
{EM1_DOMAINS}
"#
        );
        let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
        let manifest_dir = Path::new("/instances/k230/bin");
        let (document, binding) =
            composition::adapters::em1::fold(manifest_dir, &loaded.document).expect("fold EM-1");
        let binding = binding.expect("EM-1 binding");
        assert_eq!(binding.little, "little");
        assert_eq!(binding.big, "big");
        assert_eq!(binding.boundary_id, "ipcm0");
        assert_eq!(binding.big_addr, 0x200000);
        assert_eq!(
            binding.big_firmware,
            manifest_dir.join("big-core-fw_payload.bin")
        );

        let ManifestDocument::Expanded(expanded) = document else {
            panic!("expected expanded manifest");
        };
        let plan = boot_plan(&expanded, manifest_dir).expect("EM-1 boot plan");
        let root_boot = plan.root.boot().expect("root boot from little");
        assert_eq!(root_boot.firmware.as_deref(), Some("fw_jump.bin"));
        assert_eq!(root_boot.kernel.as_deref(), Some("Image"));
        assert_eq!(root_boot.dtb.as_deref(), Some("k230.dtb"));
        assert!(plan.children.boot_domains.is_empty());
        assert_eq!(plan.child_views.len(), 2);
        assert!(plan.child_views.iter().all(|child| child.boot().is_none()));
        assert!(plan.children.root_views.is_empty());
        assert_eq!(plan.children.boundaries.len(), 1);
        let caps = plan.children.boundaries[0].capabilities();
        assert!(caps.contains(rhetsim_component::BoundaryCapabilities::SYNC));
        assert!(caps.contains(rhetsim_component::BoundaryCapabilities::POWER_CONTROL));
        assert!(!caps.contains(rhetsim_component::BoundaryCapabilities::ADDRESS_WINDOW));
        assert_eq!(plan.children.power.grants().len(), 1);
        let root_assets = plan
            .boot_assets
            .domain(&rhetsim_component::DomainPath::root())
            .expect("root assets");
        assert!(root_assets.runnable);
        let little_assets = plan
            .boot_assets
            .domain(&rhetsim_component::DomainPath::new("little"))
            .expect("little plan");
        assert_eq!(
            little_assets.role,
            rhetsim_manifest::BootDomainRole::PassiveChild
        );
        assert!(little_assets.assets.is_empty());
    }

    #[test]
    fn boundary_boot_retains_root_views_and_power() {
        let expanded = manifest_of(
            r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"
always_on = true

[[domains.units]]
id = "plic1"
kind = "rhetsim-intc-plic"

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "root"
window_base = 0x10000000
irq = 1
irq_sink = "plic0"

[[boundaries.sides]]
domain = "dpu0"
window_base = 0x0
irq = 2
irq_sink = "plic1"

[[power_grants]]
boundary = "mbox0"
side = "a"
target = "dpu0"
actions = ["on", "reset"]
"#,
        );
        let mut plan = boot_plan(&expanded, Path::new("")).expect("boundary boot plan");
        assert_eq!(plan.children.root_views.len(), 1);
        assert_eq!(plan.children.boundaries.len(), 1);
        assert_eq!(plan.children.power.grants().len(), 1);
        assert!(plan
            .children
            .power
            .is_always_on(&rhetsim_component::DomainPath::new("dpu0")));
        assert_eq!(plan.children.root_views[0].boundary_id, "mbox0");
        assert_eq!(plan.children.root_views[0].side, BoundarySideId::A);
        assert_eq!(plan.children.root_views[0].window_base, 0x1000_0000);
        assert_eq!(plan.children.root_views[0].irq, Some(1));
        assert_eq!(plan.children.boundaries[0].state(), BoundaryState::Created);

        let views = std::mem::take(&mut plan.children.root_views);
        let catalog = catalog().expect("catalog");
        let realizer = rhetsim_realizer::Realizer::with_catalog(Arc::new(catalog))
            .with_clock(rhetsim_component::Clock::manual());
        let root = realizer
            .realize_root_domain_with_views(&expanded, Path::new(""), views)
            .expect("realize root with boundary views");
        let bus = root
            .buses
            .mem_buses
            .get("sys-bus")
            .cloned()
            .expect("sys-bus");
        assert_eq!(
            bus.read(0x1000_0000 + 0x2C, rhetsim_core::mem::MemAccessSize::U32, 0)
                .expect("read channel id"),
            0x4348_4E4C
        );
        bus.write(
            0x1000_0000,
            rhetsim_core::mem::MemAccessSize::U32,
            0x1234_5678,
            0,
        )
        .expect("write boundary data");
        assert_eq!(
            bus.read(0x1000_0000, rhetsim_core::mem::MemAccessSize::U32, 0)
                .expect("read boundary data"),
            0x1234_5678
        );
    }

    #[test]
    fn empty_passive_child_is_realized() {
        let expanded = manifest_of(
            r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"
"#,
        );
        let plan = boot_plan(&expanded, Path::new("")).expect("empty passive child");
        assert_eq!(plan.children.domains.len(), 1);
        assert!(plan.children.domains[0].units.all_ids().is_empty());
    }

    #[test]
    fn active_child_without_boot_is_rejected() {
        let expanded = manifest_of(
            r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "host_driven" }
"#,
        );
        let error = plan_error(&expanded);
        assert!(
            error.contains("child domain 'dpu0'") && error.contains("no [domains.boot] firmware"),
            "{error}"
        );
    }

    #[test]
    fn active_child_with_boot_assets_is_reserved() {
        let expanded = manifest_of(
            r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "deterministic" }

[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x90000000
size_mb = 1

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[domains.units.config]
base = 0x94000000
num_harts = 1

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[domains.units.config]
base = 0x95000000
num_sources = 8
num_contexts = 2

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
[domains.units.config]
base = 0x96000000

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
[domains.units.config]
mem_base = 0x90000000

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x90000000, size = 1048576 },
  { unit = "clint0", base = 0x94000000, size = 65536 },
  { unit = "plic0", base = 0x95000000, size = 4194304 },
  { unit = "uart0", base = 0x96000000, size = 4096 },
]

[[domains.buses]]
kind = "irq"
id = "dpu-irq"
connections = [{ from = "uart0", to = "plic0", irq = 1 }]
"#,
        );
        let plan = boot_plan(&expanded, Path::new("")).expect("active child plan");
        assert!(plan.children.domains.is_empty());
        assert_eq!(plan.children.boot_domains.len(), 1);
        let child = &plan.children.boot_domains[0];
        assert_eq!(child.path.as_str(), "dpu0");
        assert!(child.execution.scope.is_some());

        let child_plan = plan
            .boot_assets
            .domain(&rhetsim_component::DomainPath::new("dpu0"))
            .expect("child boot plan");
        assert!(child_plan.runnable, "{:?}", child_plan.reason);
        assert_eq!(
            child_plan
                .asset(rhetsim_manifest::BootAssetKind::Firmware)
                .and_then(|asset| asset.addr),
            Some(0x9000_0000)
        );
    }

    #[test]
    fn passive_child_with_executable_unit_is_rejected() {
        let expanded = manifest_of(
            r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#,
        );
        let error = plan_error(&expanded);
        assert!(
            error.contains("is Passive but contains executable unit"),
            "{error}"
        );
    }

    #[test]
    fn child_scope_starts_then_restarts_across_reboots() {
        let mut scope = rhetsim_component::ExecutionScope::new(
            3,
            rhetsim_component::ExecutionScopeKind::Deterministic,
            rhetsim_component::ScopeOrigin::Domain(rhetsim_component::DomainPath::new("dpu0")),
        );
        assert!(!child_scope_runs(std::slice::from_ref(&scope), 3));
        boot::power::prepare_child_scope(
            &mut scope,
            rhetsim_component::DomainPowerState::On,
            false,
        )
        .expect("first start");
        assert!(child_scope_runs(std::slice::from_ref(&scope), 3));

        boot::power::prepare_child_scope(&mut scope, rhetsim_component::DomainPowerState::On, true)
            .expect("restart from running");
        assert!(child_scope_runs(std::slice::from_ref(&scope), 3));

        scope.stop().expect("stop");
        boot::power::prepare_child_scope(&mut scope, rhetsim_component::DomainPowerState::On, true)
            .expect("restart from stopped");
        assert!(child_scope_runs(std::slice::from_ref(&scope), 3));
    }

    #[test]
    fn root_preflight_runs_before_child_policy() {
        let text = r#"
schema_version = 2
name = "plan"

[[domains]]
id = "root"

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "host_driven" }
"#;
        let loaded = rhetsim_manifest::load_document_from_str(text).expect("parse manifest");
        let ManifestDocument::Expanded(expanded) = loaded.document else {
            panic!("expected expanded manifest");
        };
        let error = plan_error(&expanded);
        assert!(
            error.contains("boot requires a rhetsim-mem-dram unit"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod built_platform_tests {
    use super::*;

    #[test]
    fn groups_executable_units_by_scope() {
        let text = r#"
schema_version = 2
name = "two-scope"

[[domains]]
id = "root"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-mock"

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-mock"
"#;
        let loaded = rhetsim_manifest::load_document_from_str(text).expect("parse manifest");
        let built = build_platform(&loaded.document, Path::new(""), CheckerMode::Off, None)
            .expect("build platform");

        assert_eq!(built.scopes.len(), 2);
        assert_eq!(built.scopes[0].id, 0);
        assert_eq!(built.scopes[0].exec_units, 1);
        assert_eq!(built.scopes[1].id, 1);
        assert_eq!(built.scopes[1].exec_units, 1);
        assert_eq!(built.platform.scopes().len(), 2);
        assert_eq!(built.exec_units.len(), 2);
    }
}

#[cfg(test)]
mod dtb_tests {
    use super::*;

    fn base_dtb() -> Vec<u8> {
        let mut plic = Node::new("plic@c000000");
        plic.set_property(Property::strings("compatible", &["riscv,plic0"]));
        plic.set_property(Property::cells("phandle", &[7]));
        let mut soc = Node::new("soc");
        soc.add_child(plic);
        let mut root = Node::new("");
        root.add_child(soc);
        Fdt { root }.to_bytes().expect("build base DTB")
    }

    #[test]
    fn boundary_boot_dtb_node_is_generated() {
        let base = Fdt::parse(&base_dtb()).expect("parse base");
        assert!(plic_phandle(&base.root).is_some());
        let specs = [BoundaryDtSpec {
            base: 0x3000_0000,
            size: 0x1000,
            irq: Some(5),
            boundary_id: "mbox0",
            side: "a",
        }];
        let patched = patch_boot_dtb(&base_dtb(), None, None, None, &[], &specs, None, None)
            .expect("patch DTB");
        let fdt = Fdt::parse(&patched).expect("parse patched DTB");
        let node = fdt.find("/soc/channel@30000000").expect("channel node");
        assert_eq!(
            node.property("compatible")
                .and_then(|property| property.as_strings()),
            Some(vec!["rhetsim,boundary-channel"])
        );
        assert_eq!(node.cells("reg"), Some(vec![0, 0x3000_0000, 0, 0x1000]));
        assert_eq!(node.cells("interrupt-parent"), Some(vec![7]));
        assert_eq!(node.cells("interrupts"), Some(vec![5]));
        assert_eq!(node.string("rhetsim,boundary-id"), Some("mbox0"));
        assert_eq!(node.string("rhetsim,side"), Some("a"));
        assert_eq!(node.string("status"), Some("okay"));
    }

    #[test]
    fn boundary_dtb_without_irq_omits_interrupts() {
        let specs = [BoundaryDtSpec {
            base: 0x3000_1000,
            size: 0x1000,
            irq: None,
            boundary_id: "mbox1",
            side: "b",
        }];
        let patched = patch_boot_dtb(&base_dtb(), None, None, None, &[], &specs, None, None)
            .expect("patch DTB");
        let fdt = Fdt::parse(&patched).expect("parse patched DTB");
        let node = fdt.find("/soc/channel@30001000").expect("channel node");
        assert_eq!(
            node.property("compatible")
                .and_then(|property| property.as_strings()),
            Some(vec!["rhetsim,boundary-channel"])
        );
        assert!(node.property("interrupt-parent").is_none());
        assert!(node.property("interrupts").is_none());
        assert_eq!(node.string("rhetsim,side"), Some("b"));
    }
}
