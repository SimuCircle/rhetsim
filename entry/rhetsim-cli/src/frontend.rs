//! CLI front end: parse argv into a control Request and dispatch it.
//!
//! Run and Inspect share the same manifest source resolution
//! (`rhetsim_control::Request::resolve`); discovery flags and manifest
//! overrides are rendered/applied here.

use crate::cli::args::ParsedArgs;
use crate::cli::logging::Options;
use crate::cli::{runtime_error, usage_error, CliError};
use crate::inspect;
use crate::options_generated;
use rhetsim_control::{InspectAction, MachineRegistry, ManifestSource, Request, ScenarioProvider};
use rhetsim_manifest::ManifestDocument;
use std::io::IsTerminal;
use tracing::{info, warn};

/// Handle the machine-provider discovery flag `--list-machines`.
pub(crate) fn list_machines(parsed: &ParsedArgs) -> Result<(), CliError> {
    let registry: MachineRegistry = rhetsim_control::builtin_presets::default_registry();
    let is_arch_default = |provider: &std::sync::Arc<dyn rhetsim_control::MachineProvider>| {
        provider
            .arch()
            .and_then(rhetsim_control::builtin_presets::default_machine_for_arch)
            .is_some_and(|name| name == provider.name())
    };
    let providers = registry.providers();
    if parsed.flag("--json") {
        let entries: Vec<_> = providers
            .iter()
            .map(|provider| {
                serde_json::json!({
                    "name": provider.name(),
                    "aliases": provider.aliases(),
                    "arch": provider.arch(),
                    "default_cpu": provider.default_cpu(),
                    "description": provider.description(),
                    "default": is_arch_default(provider),
                })
            })
            .collect();
        match serde_json::to_string_pretty(&entries) {
            Ok(json) => println!("{json}"),
            Err(error) => return Err(runtime_error(format!("serialize machines: {error}"))),
        }
        return Ok(());
    }
    println!("Available machines:");
    for provider in providers {
        let aliases = if provider.aliases().is_empty() {
            "-".to_string()
        } else {
            provider.aliases().join(",")
        };
        let cpu = provider.default_cpu().unwrap_or("-");
        let arch = provider.arch().unwrap_or("-");
        let marker = if is_arch_default(&provider) {
            " (default)"
        } else {
            ""
        };
        println!(
            "  {:<20} arch={:<8} cpu={:<22} aliases={:<10} {}{}",
            provider.name(),
            arch,
            cpu,
            aliases,
            provider.description(),
            marker
        );
    }
    Ok(())
}

/// Handle the catalog-wide `--list-units` discovery flag.
pub(crate) fn list_units(parsed: &ParsedArgs) -> Result<(), CliError> {
    let catalog = match crate::catalog() {
        Ok(value) => value,
        Err(error) => return Err(runtime_error(error)),
    };
    if parsed.flag("--json") {
        let include_schema = parsed.flag("--schema");
        let mut descriptors = catalog.descriptors();
        if !include_schema {
            for descriptor in &mut descriptors {
                descriptor.schema = None;
            }
        }
        match serde_json::to_string_pretty(&descriptors) {
            Ok(json) => println!("{json}"),
            Err(error) => return Err(runtime_error(format!("serialize descriptors: {error}"))),
        }
        return Ok(());
    }
    let mut kinds = std::collections::BTreeMap::new();
    for kind in catalog.known_kinds() {
        let detail = catalog
            .get(kind)
            .map(|class| {
                let levels = class
                    .fidelities
                    .iter()
                    .map(|level| level.name())
                    .collect::<Vec<_>>()
                    .join(",");
                let models = class
                    .models
                    .iter()
                    .map(|model| format!("{}@{}", model.name, model.fidelity.name()))
                    .collect::<Vec<_>>()
                    .join(",");
                let mut detail = if models.is_empty() {
                    format!("[{levels}]")
                } else {
                    format!("[{levels}]  models=[{models}]")
                };
                if !class.profiles.is_empty() {
                    let profiles = class
                        .profiles
                        .iter()
                        .map(|profile| profile.name.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    detail.push_str(&format!("  profiles=[{profiles}]"));
                }
                detail
            })
            .unwrap_or_default();
        kinds.insert(kind.to_string(), detail);
    }
    for kind in catalog.known_kinds() {
        kinds.entry(kind.to_string()).or_insert_with(|| {
            let levels = catalog
                .get(kind)
                .map(|class| {
                    class
                        .fidelities
                        .iter()
                        .map(|level| level.name())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            format!("[{levels}]")
        });
    }
    println!("Available unit kinds:");
    for (kind, detail) in kinds {
        println!("  {kind}  {detail}");
    }
    Ok(())
}

/// Handle the catalog-wide `--print-models` discovery flag.
pub(crate) fn print_models(parsed: &ParsedArgs) -> Result<(), CliError> {
    let catalog = match crate::catalog() {
        Ok(value) => value,
        Err(error) => return Err(runtime_error(error)),
    };
    if parsed.flag("--json") {
        let families: Vec<_> = catalog
            .known_kinds()
            .into_iter()
            .filter_map(|kind| catalog.get(kind))
            .map(|class| {
                serde_json::json!({
                    "kind": &class.kind,
                    "category": &class.category,
                    "fidelities": &class.fidelities,
                    "models": &class.models,
                })
            })
            .collect();
        match serde_json::to_string_pretty(&families) {
            Ok(json) => println!("{json}"),
            Err(error) => return Err(runtime_error(format!("serialize models: {error}"))),
        }
        return Ok(());
    }
    for kind in catalog.known_kinds() {
        let Some(class) = catalog.get(kind) else {
            continue;
        };
        if class.models.is_empty() {
            continue;
        }
        println!("{kind}:");
        for model in &class.models {
            let metrics = model
                .metrics
                .iter()
                .map(|metric| metric.name)
                .collect::<Vec<_>>()
                .join(",");
            let confidence = model
                .evidence
                .confidence
                .map(rhetsim_kit::ConfidenceLevel::name)
                .unwrap_or("unset");
            println!(
                "  {}@{}  guarantees={}  metrics={}  evidence={}/{}",
                model.name,
                model.fidelity.name(),
                crate::model_guarantees_text(&model.guarantees),
                metrics,
                model.evidence.kind.name(),
                confidence
            );
        }
    }
    Ok(())
}

/// Handle the `--list-observability` declaration listing.
pub(crate) fn list_observability(parsed: &ParsedArgs) -> Result<(), CliError> {
    let declarations = rhetsim_core::observability::observability_declarations();
    if parsed.flag("--json") {
        let entries: Vec<_> = declarations
            .iter()
            .map(|declaration| {
                serde_json::json!({
                    "name": declaration.name,
                    "support": declaration.support.name(),
                    "marker": declaration.marker,
                    "note": declaration.note,
                })
            })
            .collect();
        match serde_json::to_string_pretty(&entries) {
            Ok(json) => println!("{json}"),
            Err(error) => return Err(runtime_error(format!("serialize declarations: {error}"))),
        }
        return Ok(());
    }
    println!("Observability declarations (◐ = interface + test double only):");
    for declaration in declarations {
        println!(
            "  {:<16} {}  support={}  {}",
            declaration.name,
            declaration.marker,
            declaration.support.name(),
            declaration.note
        );
    }
    Ok(())
}

pub(crate) fn parse_checker_mode(
    parsed: &ParsedArgs,
) -> Result<rhetsim_core::checker::CheckerMode, CliError> {
    match parsed.str("--checker") {
        Some(raw) => match crate::parse_checker(&raw) {
            Some(mode) => Ok(mode),
            None => Err(usage_error(format!(
                "unknown checker mode '{raw}' (expected off, warn or fail)"
            ))),
        },
        None => Ok(rhetsim_core::checker::CheckerMode::Off),
    }
}

/// Reject option combinations that would otherwise bypass `--cross-model`.
pub(crate) fn validate_cross_model_usage(
    parsed: &ParsedArgs,
    has_inspect: bool,
    dry_run: bool,
) -> Result<(), CliError> {
    if !parsed.flag("--cross-model") {
        return Ok(());
    }
    if has_inspect || dry_run {
        return Err(usage_error(
            "--cross-model cannot be combined with --dry-run or inspect options",
        ));
    }
    if parsed.str("--fidelity").is_some()
        || parsed.str("--fidelity-for").is_some()
        || parsed.str("--kpu-model").is_some()
        || parsed.str("--ai2d-model").is_some()
    {
        return Err(usage_error(
            "--cross-model cannot be combined with --fidelity/--fidelity-for/--kpu-model/--ai2d-model",
        ));
    }
    Ok(())
}

/// Run a `rhetsim run <scenario|manifest>` command line.
///
/// All sources resolve to a manifest document and flow through the same
/// control/run path as manifest and quick mode. On a TTY the default is an
/// interactive user-monitor session for platform manifests (and the guest
/// console for firmware boots); non-TTY runs default to batch unless a monitor
/// Resolved manifest source for tooling (for example replay drivers).
pub struct ResolvedSource {
    /// Loaded manifest document.
    pub document: ManifestDocument,
    /// Directory used to resolve relative asset paths.
    pub manifest_dir: std::path::PathBuf,
    /// Original manifest source.
    pub source: ManifestSource,
    /// Scenario metadata when the source was a scenario.
    pub scenario: Option<rhetsim_control::ScenarioMeta>,
}

/// Resolve the command line's manifest or scenario source without running it.
pub fn resolve_source(parsed: &ParsedArgs) -> Result<ResolvedSource, CliError> {
    let positionals = parsed.positionals();
    let registry: MachineRegistry = rhetsim_control::builtin_presets::default_registry();
    if positionals.first().map(String::as_str) == Some("run") {
        let Some(source_arg) = positionals.get(1) else {
            return Err(usage_error(format!(
                "missing run source (usage: {} run <scenario|manifest> [options])",
                parsed.program()
            )));
        };
        let path = ScenarioProvider::resolve_path(source_arg).map_err(runtime_error)?;
        let source = ManifestSource::Scenario(path.clone());
        let request = Request::Scenario {
            path,
            overrides: Box::default(),
        };
        let mut resolved = request
            .resolve(&registry)
            .map_err(|error| runtime_error(format!("Error loading scenario: {error}")))?;
        apply_document_overrides(&mut resolved.document, parsed)?;
        Ok(ResolvedSource {
            document: resolved.document,
            manifest_dir: resolved.manifest_dir,
            source,
            scenario: resolved.scenario,
        })
    } else {
        let Some(manifest_path) = positionals.first() else {
            return Err(usage_error("missing manifest path"));
        };
        let path = std::path::PathBuf::from(manifest_path);
        let source = ManifestSource::File(path.clone());
        let request = Request::Manifest {
            path,
            overrides: Box::default(),
        };
        let mut resolved = request
            .resolve(&registry)
            .map_err(|error| runtime_error(format!("Error loading manifest: {error}")))?;
        apply_document_overrides(&mut resolved.document, parsed)?;
        Ok(ResolvedSource {
            document: resolved.document,
            manifest_dir: resolved.manifest_dir,
            source,
            scenario: resolved.scenario,
        })
    }
}

/// flag is given explicitly. `--dry-run` validates and prints the boot plan.
pub(crate) fn run_command(parsed: &ParsedArgs, diag: &Options) -> Result<(), CliError> {
    let positionals = parsed.positionals();
    if positionals.first().map(String::as_str) != Some("run") {
        unreachable!("run_command is only dispatched for the run subcommand");
    }
    let Some(source_arg) = positionals.get(1) else {
        return Err(usage_error(format!(
            "missing run source (usage: {} run <scenario|manifest> [options])",
            parsed.program()
        )));
    };
    if let Some(extra) = positionals.get(2) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for run"
        )));
    }
    let path = match ScenarioProvider::resolve_path(source_arg) {
        Ok(path) => path,
        Err(error) => return Err(runtime_error(error)),
    };
    let source = ManifestSource::Scenario(path.clone());
    let action = match inspect::action(parsed) {
        Ok(action) => action,
        Err(error) => return Err(usage_error(error)),
    };
    let dry_run = parsed.flag("--dry-run");
    if dry_run && action.is_some() {
        return Err(usage_error(
            "--dry-run cannot be combined with inspect options",
        ));
    }
    validate_cross_model_usage(parsed, action.is_some(), dry_run)?;
    let request = if let Some(action) = action {
        Request::Inspect {
            source: source.clone(),
            action,
        }
    } else if dry_run {
        Request::Inspect {
            source: source.clone(),
            action: InspectAction::PrintBootPlan,
        }
    } else {
        Request::Scenario {
            path,
            overrides: Box::default(),
        }
    };
    let checker_mode = parse_checker_mode(parsed)?;
    let registry: MachineRegistry = rhetsim_control::builtin_presets::default_registry();
    let mut resolved = match request.resolve(&registry) {
        Ok(resolved) => resolved,
        Err(error) => return Err(runtime_error(format!("Error loading scenario: {error}"))),
    };
    apply_document_overrides(&mut resolved.document, parsed)?;
    if let Some(description) = resolved
        .scenario
        .as_ref()
        .and_then(|scenario| scenario.description.as_deref())
    {
        info!(target: "cli", "Scenario: {description}");
    }
    match request {
        Request::Inspect { action, .. } => {
            inspect::run(
                &action,
                &resolved.document,
                &resolved.manifest_dir,
                parsed.flag("--tree"),
            )
            .map_err(runtime_error)?;
        }
        Request::Scenario { .. } => {
            if let Some(scenario) = &resolved.scenario {
                crate::composition::plugins::verify_required_ips(&scenario.ips)
                    .map_err(runtime_error)?;
            }
            let scenario = resolved.scenario.clone();
            let is_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            let context = crate::RunContext::for_run(parsed, is_tty, scenario);
            if parsed.flag("--cross-model") {
                crate::cross_model::run(
                    &resolved.document,
                    &resolved.manifest_dir,
                    &source,
                    parsed,
                    diag,
                    checker_mode,
                    context,
                )?;
            } else {
                crate::run_document(
                    &resolved.document,
                    &resolved.manifest_dir,
                    &source,
                    parsed,
                    diag,
                    checker_mode,
                    context,
                )?;
            }
        }
        Request::Quick { .. } | Request::Manifest { .. } => {
            unreachable!("run command built an unexpected request")
        }
    }
    Ok(())
}

/// Run a manifest-mode command line: resolve the source, apply CLI
/// overrides, then dispatch Inspect or execute.
pub(crate) fn run_manifest_mode(parsed: &ParsedArgs, diag: &Options) -> Result<(), CliError> {
    let Some(manifest_path) = parsed.positionals().first() else {
        if parsed.flag("--error-json") {
            return Err(usage_error("missing manifest path"));
        }
        // Keep the stable output order: error line first, then usage.
        eprintln!("{}: error: missing manifest path", parsed.program());
        options_generated::print_usage();
        return Err(usage_error(""));
    };
    let path = std::path::PathBuf::from(manifest_path);
    let action = match inspect::action(parsed) {
        Ok(action) => action,
        Err(error) => return Err(usage_error(error)),
    };
    let source = ManifestSource::File(path.clone());
    validate_cross_model_usage(parsed, action.is_some(), parsed.flag("--dry-run"))?;
    let request = match action {
        Some(action) => Request::Inspect {
            source: source.clone(),
            action,
        },
        None => Request::Manifest {
            path,
            overrides: Box::default(),
        },
    };
    let checker_mode = parse_checker_mode(parsed)?;

    let registry: MachineRegistry = rhetsim_control::builtin_presets::default_registry();
    let mut resolved = match request.resolve(&registry) {
        Ok(resolved) => resolved,
        Err(error) => return Err(runtime_error(format!("Error loading manifest: {error}"))),
    };
    apply_document_overrides(&mut resolved.document, parsed)?;

    match request {
        Request::Inspect { action, .. } => {
            inspect::run(
                &action,
                &resolved.document,
                &resolved.manifest_dir,
                parsed.flag("--tree"),
            )
            .map_err(runtime_error)?;
        }
        Request::Manifest { .. } => {
            if parsed.flag("--cross-model") {
                crate::cross_model::run(
                    &resolved.document,
                    &resolved.manifest_dir,
                    &source,
                    parsed,
                    diag,
                    checker_mode,
                    crate::RunContext::default(),
                )?;
            } else {
                crate::run_document(
                    &resolved.document,
                    &resolved.manifest_dir,
                    &source,
                    parsed,
                    diag,
                    checker_mode,
                    crate::RunContext::default(),
                )?;
            }
        }
        Request::Scenario { .. } => unreachable!("manifest mode built a scenario request"),
        Request::Quick { .. } => unreachable!("manifest mode built a non-quick request"),
    }
    Ok(())
}

/// Apply CLI fidelity/model overrides to a resolved document.
pub(crate) fn apply_document_overrides(
    document: &mut ManifestDocument,
    parsed: &ParsedArgs,
) -> Result<(), CliError> {
    if let Some(raw) = parsed.str("--fidelity") {
        let Some(request) = crate::parse_fidelity(&raw) else {
            return Err(usage_error(format!(
                "unknown fidelity '{raw}' (expected fast, balanced, accurate or a level name)"
            )));
        };
        crate::apply_fidelity_override(document, request);
    }
    if let Some(raw) = parsed.str("--fidelity-for") {
        let Some(pairs) = crate::parse_fidelity_for(&raw) else {
            return Err(usage_error(format!(
                "invalid --fidelity-for '{raw}' (expected kind=level[,kind=level])"
            )));
        };
        crate::apply_fidelity_for(document, &pairs);
    }
    let mut fidelity_warnings = Vec::new();
    let catalog = crate::catalog().map_err(runtime_error)?;
    if let Some(model) = parsed.str("--kpu-model") {
        if model != "functional" && model != "performance" {
            return Err(usage_error(format!(
                "unknown --kpu-model '{model}' (expected functional or performance)"
            )));
        }
        crate::apply_model_family_override(
            document,
            "kpu",
            &model,
            &catalog,
            &mut fidelity_warnings,
        );
    }
    if let Some(model) = parsed.str("--ai2d-model") {
        if model != "functional" && model != "performance" {
            return Err(usage_error(format!(
                "unknown --ai2d-model '{model}' (expected functional or performance)"
            )));
        }
        crate::apply_model_family_override(
            document,
            "ai2d",
            &model,
            &catalog,
            &mut fidelity_warnings,
        );
    }
    for warning in fidelity_warnings {
        warn!(target: "fidelity", "{}", warning);
    }
    Ok(())
}
