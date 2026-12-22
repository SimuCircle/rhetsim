//! CLI process entry, help/error reporting, and command dispatch.

use crate::cli;
use crate::cli::args::ParsedArgs;
use crate::{authoring, composition, frontend, ip, options_generated, quick, subcommands};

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

/// Clear process-scoped startup plugins/IPs and extra component classes
/// (embedding/test hook). Drop all catalogs and sessions that reference the
/// previous composition before calling this.
#[doc(hidden)]
pub fn reset_composition_state() {
    crate::composition::reset_process_state();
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
    if let Some(evidence_path) = parsed.str("--replay") {
        if evidence_path.trim().is_empty() {
            return Err(cli::usage_error("--replay requires a non-empty path"));
        }
        let first = parsed.positionals().first().map(String::as_str);
        if let Some(
            command @ ("inspect" | "validate" | "evidence" | "completion" | "component"
            | "conformance" | "ip"),
        ) = first
        {
            return Err(cli::usage_error(format!(
                "--replay cannot be combined with {command}"
            )));
        }
        if parsed.is_quick_mode() || parsed.positionals().is_empty() {
            return Err(crate::replay::unsupported_source_error());
        }
        let resolved = frontend::resolve_source(parsed)?;
        if let Some(scenario) = &resolved.scenario {
            composition::plugins::verify_required_ips(&scenario.ips).map_err(cli::runtime_error)?;
        }
        let markers = resolved
            .scenario
            .as_ref()
            .map(|scenario| scenario.markers.clone())
            .unwrap_or_default();
        let run = crate::replay::run(
            &resolved.document,
            &resolved.manifest_dir,
            &resolved.source,
            parsed,
            diag,
            std::path::Path::new(&evidence_path),
            &markers,
        );
        crate::replay::print_summary(&run);
        return run.result;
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
