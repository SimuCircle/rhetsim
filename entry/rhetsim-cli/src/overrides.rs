//! Boot, manifest, fidelity, and model-family command-line overrides.

use crate::catalog;
use crate::cli;
use crate::cli::args::ParsedArgs;
use crate::quick;
use rhetsim_kit::ExecutionBinding;
use rhetsim_manifest::manifest::Manifest;
use rhetsim_manifest::{FidelityRequest, ManifestDocument};
use std::path::Path;
use tracing::error;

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
    let initrd = match parsed.str("--initrd") {
        Some(value) if value.is_empty() => Some(String::new()),
        Some(value) => Some(
            std::path::absolute(&value)
                .map_err(|error| cli::CliError::runtime(format!("resolve --initrd: {error}")))?
                .to_string_lossy()
                .into_owned(),
        ),
        None => None,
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
        initrd,
        dtb: boot_path("--dtb")?,
        kernel_addr: addr("--kernel-addr")?,
        dtb_addr: addr("--dtb-addr")?,
        initrd_addr: addr("--initrd-addr")?,
        append: parsed.str("--append").or_else(|| parsed.str("-append")),
    })
}

pub(crate) fn flat_manifest(document: &ManifestDocument) -> Option<Manifest> {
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

pub(crate) fn apply_fidelity_override(document: &mut ManifestDocument, request: FidelityRequest) {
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

pub(crate) fn apply_fidelity_for(
    document: &mut ManifestDocument,
    pairs: &[(String, FidelityRequest)],
) {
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

pub(crate) fn apply_model_family_override(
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

pub(crate) fn expand_document(
    document: &ManifestDocument,
) -> Result<rhetsim_manifest::ExpandedManifest, String> {
    let catalog = catalog()?;
    let expanded = document
        .to_expanded_with_catalog(&catalog)
        .map_err(|error| error.to_string())?;
    Ok(expanded)
}

pub(crate) fn parse_fidelity(value: &str) -> Option<FidelityRequest> {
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
pub(crate) fn parse_fidelity_for(value: &str) -> Option<Vec<(String, FidelityRequest)>> {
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

pub(crate) fn model_guarantees_text(guarantees: &rhetsim_kit::class::ModelGuarantees) -> String {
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
