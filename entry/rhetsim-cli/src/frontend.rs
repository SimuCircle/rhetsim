//! CLI front end: parse argv into a control Request and dispatch it.
//!
//! Run and Inspect share the same manifest source resolution
//! (`rhetsim_control::Request::resolve`); discovery flags and manifest
//! overrides are rendered/applied here.

use crate::cli::args::ParsedArgs;
use crate::cli::logging::Options;
use crate::cli::{runtime_error, usage_error};
use crate::inspect;
use rhetsim_control::{MachineRegistry, ManifestSource, Request};
use rhetsim_manifest::ManifestDocument;
use tracing::warn;

/// Handle the machine-provider discovery flag `--list-machines`.
pub(crate) fn list_machines(parsed: &ParsedArgs) {
    let registry: MachineRegistry = rhetsim_control::providers::default_registry();
    let default_name = registry
        .get(rhetsim_control::providers::default_machine().as_str())
        .map(|provider| provider.name());
    let providers = registry.providers();
    if parsed.flag("--json") {
        let entries: Vec<_> = providers
            .iter()
            .map(|provider| {
                serde_json::json!({
                    "name": provider.name(),
                    "aliases": provider.aliases(),
                    "default_cpu": provider.default_cpu(),
                    "description": provider.description(),
                    "default": Some(provider.name()) == default_name,
                })
            })
            .collect();
        match serde_json::to_string_pretty(&entries) {
            Ok(json) => println!("{json}"),
            Err(error) => runtime_error(format!("serialize machines: {error}")),
        }
        return;
    }
    println!("Available machines:");
    for provider in providers {
        let aliases = if provider.aliases().is_empty() {
            "-".to_string()
        } else {
            provider.aliases().join(",")
        };
        let cpu = provider.default_cpu().unwrap_or("-");
        let marker = if Some(provider.name()) == default_name {
            " (default)"
        } else {
            ""
        };
        println!(
            "  {:<20} cpu={:<22} aliases={:<10} {}{}",
            provider.name(),
            cpu,
            aliases,
            provider.description(),
            marker
        );
    }
}

/// Handle the catalog-wide `--list-units` discovery flag.
pub(crate) fn list_units(parsed: &ParsedArgs) {
    let (catalog, registry) = match crate::catalog_and_registry() {
        Ok(value) => value,
        Err(error) => runtime_error(error),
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
            Err(error) => runtime_error(format!("serialize descriptors: {error}")),
        }
        return;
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
                if models.is_empty() {
                    format!("[{levels}]")
                } else {
                    format!("[{levels}]  models=[{models}]")
                }
            })
            .unwrap_or_default();
        kinds.insert(kind.to_string(), detail);
    }
    for kind in registry.known_kinds() {
        kinds.entry(kind.to_string()).or_insert_with(|| {
            let levels = registry
                .describe(kind)
                .map(|desc| {
                    desc.fidelity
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
}

/// Handle the catalog-wide `--print-models` discovery flag.
pub(crate) fn print_models(parsed: &ParsedArgs) {
    let (catalog, _registry) = match crate::catalog_and_registry() {
        Ok(value) => value,
        Err(error) => runtime_error(error),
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
            Err(error) => runtime_error(format!("serialize models: {error}")),
        }
        return;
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
            println!(
                "  {}@{}  guarantees={}  metrics={}",
                model.name,
                model.fidelity.name(),
                crate::model_guarantees_text(&model.guarantees),
                metrics
            );
        }
    }
}

/// Run a manifest-mode command line: resolve the source, apply CLI
/// overrides, then dispatch Inspect or execute.
pub(crate) fn run_manifest_mode(parsed: &ParsedArgs, diag: &Options) {
    let Some(manifest_path) = parsed.positionals().first() else {
        eprintln!("rhetsim-cli: error: missing manifest path");
        crate::print_usage();
        std::process::exit(crate::cli::EXIT_USAGE);
    };
    let path = std::path::PathBuf::from(manifest_path);
    let action = match inspect::action(parsed) {
        Ok(action) => action,
        Err(error) => usage_error(error),
    };
    let source = ManifestSource::File(path.clone());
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
    let checker_mode = match parsed.str("--checker") {
        Some(raw) => match crate::parse_checker(&raw) {
            Some(mode) => mode,
            None => usage_error(format!(
                "unknown checker mode '{raw}' (expected off, warn or fail)"
            )),
        },
        None => rhetsim_core::checker::CheckerMode::Off,
    };

    let registry: MachineRegistry = rhetsim_control::providers::default_registry();
    let mut resolved = match request.resolve(&registry) {
        Ok(resolved) => resolved,
        Err(error) => runtime_error(format!("Error loading manifest: {error}")),
    };
    apply_document_overrides(&mut resolved.document, parsed);

    match request {
        Request::Inspect { action, .. } => {
            if let Err(error) = inspect::run(&action, &resolved.document, &resolved.manifest_dir) {
                runtime_error(error);
            }
        }
        Request::Manifest { .. } => {
            crate::run_document(
                &resolved.document,
                &resolved.manifest_dir,
                &source,
                parsed,
                diag,
                checker_mode,
            );
        }
        Request::Quick { .. } => unreachable!("manifest mode built a non-quick request"),
    }
}

/// Apply CLI fidelity/model overrides to a resolved document.
pub(crate) fn apply_document_overrides(document: &mut ManifestDocument, parsed: &ParsedArgs) {
    if let Some(raw) = parsed.str("--fidelity") {
        let Some(request) = crate::parse_fidelity(&raw) else {
            usage_error(format!(
                "unknown fidelity '{raw}' (expected fast, balanced, accurate or a level name)"
            ));
        };
        crate::apply_fidelity_override(document, request);
    }
    if let Some(raw) = parsed.str("--fidelity-for") {
        let Some(pairs) = crate::parse_fidelity_for(&raw) else {
            usage_error(format!(
                "invalid --fidelity-for '{raw}' (expected kind=level[,kind=level])"
            ));
        };
        crate::apply_fidelity_for(document, &pairs);
    }
    let mut fidelity_warnings = Vec::new();
    if let Some(model) = parsed.str("--k230-kpu-model") {
        if model != "functional" && model != "performance" {
            usage_error(format!(
                "unknown --k230-kpu-model '{model}' (expected functional or performance)"
            ));
        }
        crate::apply_kind_model_override(
            document,
            "rhetsim-accel-kpu",
            &model,
            &mut fidelity_warnings,
        );
    }
    if let Some(model) = parsed.str("--k230-ai2d-model") {
        if model != "functional" && model != "performance" {
            usage_error(format!(
                "unknown --k230-ai2d-model '{model}' (expected functional or performance)"
            ));
        }
        crate::apply_kind_model_override(
            document,
            "rhetsim-accel-ai2d",
            &model,
            &mut fidelity_warnings,
        );
    }
    if let Err(error) =
        rhetsim_manifest::fidelity::normalize_legacy_fidelity(document, &mut fidelity_warnings)
    {
        runtime_error(format!("Error normalizing fidelity: {error}"));
    }
    for warning in fidelity_warnings {
        warn!(target: "fidelity", "{}", warning);
    }
}
