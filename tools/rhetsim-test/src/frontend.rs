//! Test-frontend argument table, help text and CLI dispatch.

use rhetsim_cli::cli::args::ParsedArgs;
use rhetsim_cli::cli::help::{self as help_mod, HelpTable};
use rhetsim_cli::cli::{logging, CliError};
use rhetsim_cli::options_generated::{self, HelpSectionDef, OptDef, StaticSectionDef};

use crate::test_options::{
    EXTRA_HELP_SECTIONS, EXTRA_OPTIONS, TEST_STATIC_SECTIONS, TEST_USAGE_LINES,
};

/// Canonical test-frontend binary name.
pub const PROGRAM: &str = "rhetsim-test";

/// Combined option table (user CLI options plus test-only hooks).
pub fn options() -> Vec<OptDef> {
    let mut options = options_generated::OPTIONS.to_vec();
    options.extend_from_slice(EXTRA_OPTIONS);
    options
}

fn help_sections() -> Vec<HelpSectionDef> {
    let mut sections = options_generated::HELP_SECTIONS.to_vec();
    sections.extend_from_slice(EXTRA_HELP_SECTIONS);
    sections
}

fn static_sections() -> Vec<StaticSectionDef> {
    let mut sections = options_generated::STATIC_SECTIONS.to_vec();
    sections.extend_from_slice(TEST_STATIC_SECTIONS);
    sections
}

pub fn help_text(
    options: &[OptDef],
    sections: &[HelpSectionDef],
    static_sections: &[StaticSectionDef],
    include_dev: bool,
    topic: Option<&str>,
) -> Result<String, String> {
    let table = HelpTable {
        binary: PROGRAM,
        options,
        help_sections: sections,
        static_sections,
        usage_lines: TEST_USAGE_LINES,
    };
    help_mod::help_text(&table, include_dev, topic)
}

/// Render help text for the test frontend.
pub fn help_text_for(include_dev: bool, topic: Option<&str>) -> Result<String, String> {
    let options = options();
    let sections = help_sections();
    let statics = static_sections();
    help_text(&options, &sections, &statics, include_dev, topic)
}

/// Validate argv against the combined test-frontend option table.
pub fn validate_args(args: &[String]) -> Result<(), String> {
    help_mod::validate_args(&options(), args)
}

/// Whether `arg` selects quick mode for the test frontend.
pub fn is_quick_flag(arg: &str) -> bool {
    help_mod::is_quick_flag(&options(), arg)
}

/// Usage text for the test frontend (user options only).
pub fn usage_text() -> String {
    let options = options();
    let sections = help_sections();
    let statics = static_sections();
    help_text(&options, &sections, &statics, false, None).expect("usage exists")
}

/// Parse argv for the test frontend.
pub fn parse(args: &[String]) -> Result<ParsedArgs, String> {
    ParsedArgs::parse_with(args, PROGRAM, &options())
}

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

/// Run the test frontend with explicit argv (including argv[0]).
pub fn run_args(args: &[String]) -> Result<(), CliError> {
    if args.len() < 2 {
        eprint!("{}", usage_text());
        return Err(CliError::usage(""));
    }
    let parsed = parse(args).map_err(rhetsim_cli::cli::usage_error)?;
    if parsed.flag("--help") || parsed.flag("--help-all") {
        // The test binary shows developer options in --help by default.
        let include_dev = true;
        let topic = help_topic(args);
        if topic.is_some() && args.len() > 3 {
            return Err(CliError::usage("help accepts at most one topic"));
        }
        let options = options();
        let sections = help_sections();
        let statics = static_sections();
        match help_text(&options, &sections, &statics, include_dev, topic) {
            Ok(text) => {
                print!("{text}");
                return Ok(());
            }
            Err(error) => return Err(CliError::usage(error)),
        }
    }
    if parsed.flag("--version") {
        print!("{}", options_generated::version_text_for(PROGRAM));
        return Ok(());
    }
    if parsed.flag("--cross-model") {
        return Err(CliError::usage(
            "--cross-model is not available for the test binary",
        ));
    }
    rhetsim_cli::composition::plugins::init_from_args(&parsed)?;
    let diag = logging::init(args)?;
    validate_flag_combinations(&parsed)?;
    if let Some(evidence_path) = parsed.str("--replay") {
        if evidence_path.trim().is_empty() {
            return Err(CliError::usage("--replay requires a non-empty path"));
        }
        let resolved = rhetsim_cli::frontend::resolve_source(&parsed)?;
        if let Some(scenario) = &resolved.scenario {
            rhetsim_cli::composition::plugins::verify_required_ips(&scenario.ips)
                .map_err(rhetsim_cli::cli::runtime_error)?;
        }
        let markers = resolved
            .scenario
            .as_ref()
            .map(|scenario| scenario.markers.clone())
            .unwrap_or_default();
        return crate::replay::run(
            &resolved.document,
            &resolved.manifest_dir,
            &resolved.source,
            &parsed,
            &diag,
            std::path::Path::new(&evidence_path),
            &markers,
        );
    }
    let Some(report_paths) = crate::report::ReportPaths::from_args(&parsed)? else {
        return rhetsim_cli::dispatch(&parsed, &diag);
    };
    type CapturedSummary =
        std::rc::Rc<std::cell::RefCell<Option<(rhetsim_cli::RunSummary, Option<String>)>>>;
    let captured: CapturedSummary = std::rc::Rc::new(std::cell::RefCell::new(None));
    struct Capture(CapturedSummary);
    impl rhetsim_cli::RunSummaryObserver for Capture {
        fn completed(&mut self, summary: &rhetsim_cli::RunSummary, runtime_error: Option<&str>) {
            *self.0.borrow_mut() = Some((summary.clone(), runtime_error.map(str::to_string)));
        }
    }
    let result = rhetsim_cli::with_run_summary_observer(
        Box::new(Capture(std::rc::Rc::clone(&captured))),
        || rhetsim_cli::dispatch(&parsed, &diag),
    );
    if let Some((summary, runtime_error)) = captured.borrow_mut().take() {
        let context = crate::report::ReportContext::from_summary(&summary);
        if result.is_ok() && runtime_error.is_none() {
            crate::report::write(&report_paths, &context, true, 0).map_err(CliError::runtime)?;
        } else if let Err(CliError::Runtime(message)) = &result {
            if let Err(error) = crate::report::write(
                &report_paths,
                &context,
                false,
                rhetsim_cli::cli::EXIT_RUNTIME,
            ) {
                return Err(CliError::runtime(format!(
                    "{message} (also failed to write test report: {error})"
                )));
            }
        }
    }
    result
}

fn validate_flag_combinations(parsed: &ParsedArgs) -> Result<(), CliError> {
    let first = parsed.positionals().first().map(String::as_str);
    let has_report = parsed.str("--report-json").is_some() || parsed.str("--report-md").is_some();
    let has_replay = parsed.str("--replay").is_some();
    if let Some(command) = first {
        match command {
            "inspect" | "validate" | "evidence" | "completion" | "component" | "conformance"
            | "ip" => {
                if has_replay {
                    return Err(CliError::usage(format!(
                        "--replay cannot be combined with {command}"
                    )));
                }
                if has_report {
                    return Err(CliError::usage(format!(
                        "--report-json/--report-md cannot be combined with {command}"
                    )));
                }
            }
            "run" => {
                let action =
                    rhetsim_cli::inspect::action(parsed).map_err(rhetsim_cli::cli::usage_error)?;
                let dry_run = parsed.flag("--dry-run");
                if has_replay && (dry_run || action.is_some()) {
                    return Err(CliError::usage(
                        "--replay cannot be combined with inspect options or --dry-run",
                    ));
                }
                if (dry_run || action.is_some()) && has_report {
                    return Err(CliError::usage(
                        "--report-json/--report-md require a run, not inspect or --dry-run",
                    ));
                }
            }
            _ => {}
        }
    }
    let is_run_subcommand = first == Some("run");
    if !is_run_subcommand && !parsed.is_quick_mode() && first.is_some() {
        let action = rhetsim_cli::inspect::action(parsed).map_err(rhetsim_cli::cli::usage_error)?;
        if has_report && action.is_some() {
            return Err(CliError::usage(
                "--report-json/--report-md require a run, not inspect or --dry-run",
            ));
        }
        if has_replay && action.is_some() {
            return Err(CliError::usage(
                "--replay cannot be combined with inspect options",
            ));
        }
    }
    Ok(())
}
