//! Read-only manifest inspection dispatch.
//!
//! Inspect actions and run share the same resolved manifest source; this
//! module only validates the CLI action flags and renders the document.

use crate::cli::args::ParsedArgs;
use rhetsim_control::InspectAction;
use rhetsim_manifest::ManifestDocument;
use std::path::{Path, PathBuf};

/// Infer a read-only inspection action from CLI flags.
pub(crate) fn action(parsed: &ParsedArgs) -> Result<Option<InspectAction>, String> {
    if parsed.flag("--tree") && !parsed.flag("--list-domains") {
        return Err("--tree requires --list-domains".to_string());
    }
    let mut selected: Vec<(&str, InspectAction)> = Vec::new();
    if parsed.flag("--print-manifest") {
        selected.push(("--print-manifest", InspectAction::PrintManifest));
    }
    if parsed.flag("--print-expanded") {
        selected.push(("--print-expanded", InspectAction::PrintExpanded));
    }
    if parsed.flag("--print-dtb") {
        selected.push(("--print-dtb", InspectAction::PrintDtb));
    }
    if parsed.flag("--print-boot-plan") {
        selected.push(("--print-boot-plan", InspectAction::PrintBootPlan));
    }
    if parsed.flag("--list-domains") {
        selected.push(("--list-domains", InspectAction::ListDomains));
    }
    if parsed.flag("--list-scopes") {
        selected.push(("--list-scopes", InspectAction::ListScopes));
    }
    if parsed.flag("--list-boundaries") {
        selected.push(("--list-boundaries", InspectAction::ListBoundaries));
    }
    if parsed.flag("--list-power") {
        selected.push(("--list-power", InspectAction::ListPower));
    }
    if parsed.flag("--flatten") || parsed.flag("--manifest-out") {
        let out = parsed
            .str_all("--manifest-out")
            .into_iter()
            .next()
            .map(PathBuf::from);
        selected.push(("--flatten", InspectAction::Flatten { out }));
    }
    if selected.len() > 1 {
        let names: Vec<&str> = selected.iter().map(|(name, _)| *name).collect();
        return Err(format!(
            "{} cannot be combined with other inspect options",
            names.join("/")
        ));
    }
    Ok(selected.pop().map(|(_, action)| action))
}

/// Render one inspect action against a resolved manifest document.
pub(crate) fn run(
    action: &InspectAction,
    document: &ManifestDocument,
    manifest_dir: &Path,
    tree: bool,
) -> Result<(), String> {
    match action {
        InspectAction::PrintManifest => {
            let Some(manifest) = crate::flat_manifest(document) else {
                return Err("manifest cannot be flattened".to_string());
            };
            let text = rhetsim_manifest::loader::to_toml(&manifest)
                .map_err(|error| format!("serialize manifest: {error}"))?;
            print!("{text}");
        }
        InspectAction::PrintExpanded => {
            let expanded = crate::expand_document(document)?;
            let expanded = expanded
                .canonicalized()
                .map_err(|error| format!("Invalid domain tree: {error}"))?;
            let text = expanded
                .to_toml()
                .map_err(|error| format!("Error serializing expanded manifest: {error}"))?;
            print!("{text}");
        }
        InspectAction::PrintDtb => {
            let path = document
                .boot()
                .and_then(|boot| boot.dtb.as_deref())
                .ok_or_else(|| "manifest has no DTB to print".to_string())?;
            let bytes =
                std::fs::read(path).map_err(|error| format!("read DTB '{path}': {error}"))?;
            let fdt = rhetsim_fdt::Fdt::parse(&bytes)
                .map_err(|error| format!("parse DTB '{path}': {error}"))?;
            print!("{}", fdt.to_dts());
        }
        InspectAction::PrintBootPlan => {
            let expanded = crate::expand_document(document)?;
            let catalog = crate::catalog()?;
            let plan = rhetsim_manifest::plan_boot_assets(&expanded, manifest_dir, &catalog)
                .map_err(|error| format!("Error planning boot assets: {error}"))?;
            let steps = expanded
                .root_boot()
                .map(|boot| boot.sequence.as_slice())
                .unwrap_or(&[]);
            crate::print_boot_plan(&plan, &expanded.name, steps);
        }
        InspectAction::ListDomains => {
            let expanded = crate::expand_document(document)?;
            let plans = expanded
                .domain_plan()
                .map_err(|error| format!("Invalid domain tree: {error}"))?;
            let catalog = crate::catalog()?;
            let scope_plan = rhetsim_realizer::plan_scopes(&expanded, &catalog)
                .map_err(|error| format!("Invalid execution scopes: {error}"))?;
            crate::print_domains(&expanded, &plans, &scope_plan, tree);
        }
        InspectAction::ListScopes => {
            let expanded = crate::expand_document(document)?;
            let plans = expanded
                .domain_plan()
                .map_err(|error| format!("Invalid domain tree: {error}"))?;
            let catalog = crate::catalog()?;
            let scope_plan = rhetsim_realizer::plan_scopes(&expanded, &catalog)
                .map_err(|error| format!("Invalid execution scopes: {error}"))?;
            crate::print_scopes(&expanded, &plans, &scope_plan);
        }
        InspectAction::ListBoundaries => {
            let expanded = crate::expand_document(document)?;
            let plans = expanded
                .domain_plan()
                .map_err(|error| format!("Invalid domain tree: {error}"))?;
            crate::print_boundaries(&expanded, &plans);
        }
        InspectAction::ListPower => {
            let expanded = crate::expand_document(document)?;
            let plans = expanded
                .domain_plan()
                .map_err(|error| format!("Invalid domain tree: {error}"))?;
            let catalog = crate::catalog()?;
            let scope_plan = rhetsim_realizer::plan_scopes(&expanded, &catalog)
                .map_err(|error| format!("Invalid execution scopes: {error}"))?;
            crate::print_power(&expanded, &plans, &scope_plan);
        }
        InspectAction::Flatten { out } => {
            let Some(manifest) = crate::flat_manifest(document) else {
                return Err("manifest cannot be flattened".to_string());
            };
            let text = rhetsim_manifest::loader::to_toml(&manifest)
                .map_err(|error| format!("Error flattening manifest: {error}"))?;
            match out {
                Some(path) => {
                    let display = path.display().to_string();
                    std::fs::write(path, text)
                        .map_err(|error| format!("Error writing {display}: {error}"))?;
                }
                None => print!("{text}"),
            }
        }
        InspectAction::Schema => {
            return Err("schema inspection is not supported for a manifest source".to_string());
        }
    }
    Ok(())
}
