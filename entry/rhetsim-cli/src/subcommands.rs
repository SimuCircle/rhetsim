//! User-facing subcommands: `inspect`, `validate` and `evidence show`.
//!
//! The subcommands share the same manifest/scenario resolution and inspect
//! actions as the legacy flag-based CLI paths. `--json` emits deterministic
//! machine-readable output for the new user-facing surfaces.

use crate::cli::args::ParsedArgs;
use crate::cli::{runtime_error, usage_error, Binary, CliError};
use rhetsim_control::replay::ReplayEvidence;
use rhetsim_control::ScenarioProvider;
use rhetsim_manifest::ManifestDocument;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path};

fn print_json(value: &Value) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| runtime_error(format!("serialize JSON: {error}")))?;
    println!("{text}");
    Ok(())
}

fn subcommand_source<'a>(
    parsed: &'a ParsedArgs,
    command: &str,
    binary: Binary,
) -> Result<&'a str, CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some(command));
    let Some(source) = positionals.get(1) else {
        return Err(usage_error(format!(
            "missing {command} source (usage: {} {command} <source> [options])",
            binary.key()
        )));
    };
    if let Some(extra) = positionals.get(2) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for {command}"
        )));
    }
    Ok(source)
}

pub(crate) fn reject_run_only_flags(parsed: &ParsedArgs, command: &str) -> Result<(), CliError> {
    if parsed.flag("--dry-run") {
        return Err(usage_error(format!(
            "--dry-run cannot be combined with {command}"
        )));
    }
    if parsed.str("--replay").is_some() {
        return Err(usage_error(format!(
            "--replay cannot be combined with {command}"
        )));
    }
    if parsed.str("--report-json").is_some() || parsed.str("--report-md").is_some() {
        return Err(usage_error(format!(
            "--report-json/--report-md cannot be combined with {command}"
        )));
    }
    Ok(())
}

pub(crate) fn reject_inspection_flags(parsed: &ParsedArgs, command: &str) -> Result<(), CliError> {
    if crate::inspect::action(parsed)
        .map_err(usage_error)?
        .is_some()
    {
        return Err(usage_error(format!(
            "inspection flags cannot be combined with {command}"
        )));
    }
    Ok(())
}

/// `rhetsim completion <bash|zsh|fish>`.
pub(crate) fn completion_command(parsed: &ParsedArgs, binary: Binary) -> Result<(), CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some("completion"));
    let Some(shell) = positionals.get(1) else {
        return Err(usage_error(format!(
            "missing completion shell (usage: {} completion <bash|zsh|fish>)",
            binary.key()
        )));
    };
    if let Some(extra) = positionals.get(2) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for completion"
        )));
    }
    reject_run_only_flags(parsed, "completion")?;
    reject_inspection_flags(parsed, "completion")?;
    if parsed.flag("--json") {
        return Err(usage_error("--json is not supported for completion"));
    }
    let script = crate::completion::script(shell, binary).map_err(usage_error)?;
    print!("{script}");
    Ok(())
}

fn load_source(arg: &str) -> Result<rhetsim_control::ResolvedSource, CliError> {
    let path = ScenarioProvider::resolve_path(arg).map_err(runtime_error)?;
    ScenarioProvider::load(&path).map_err(|error| {
        runtime_error(format!(
            "Error loading source '{}': {error}",
            path.display()
        ))
    })
}

fn expand_source(
    document: &ManifestDocument,
) -> Result<rhetsim_manifest::ExpandedManifest, CliError> {
    let expanded = crate::expand_document(document).map_err(runtime_error)?;
    expanded
        .canonicalized()
        .map_err(|error| runtime_error(format!("Invalid domain tree: {error}")))
}

/// `rhetsim inspect <source> [inspection flags] [--json]`.
pub(crate) fn inspect_command(parsed: &ParsedArgs, binary: Binary) -> Result<(), CliError> {
    let source_arg = subcommand_source(parsed, "inspect", binary)?;
    reject_run_only_flags(parsed, "inspect")?;
    let action = crate::inspect::action(parsed).map_err(usage_error)?;
    let json = parsed.flag("--json");
    if json && action.is_some() {
        return Err(usage_error(
            "--json is only supported for the default inspect overview; omit legacy inspection flags",
        ));
    }
    let mut resolved = load_source(source_arg)?;
    crate::frontend::apply_document_overrides(&mut resolved.document, parsed)?;
    if let Some(action) = action {
        return crate::inspect::run(
            &action,
            &resolved.document,
            &resolved.manifest_dir,
            parsed.flag("--tree"),
        )
        .map_err(runtime_error);
    }

    let expanded = expand_source(&resolved.document)?;
    let catalog = crate::catalog()?;
    let plans = expanded
        .domain_plan()
        .map_err(|error| runtime_error(format!("Invalid domain tree: {error}")))?;
    let scope_plan = rhetsim_realizer::plan_scopes(&expanded, &catalog)
        .map_err(|error| runtime_error(format!("Invalid execution scopes: {error}")))?;
    let catalog = crate::catalog()?;
    let asset_plan =
        rhetsim_manifest::plan_boot_assets(&expanded, &resolved.manifest_dir, &catalog)
            .map_err(|error| runtime_error(format!("Error planning boot assets: {error}")))?;
    let steps = expanded
        .root_boot()
        .map(|boot| boot.sequence.as_slice())
        .unwrap_or(&[]);

    if json {
        let domains: Vec<Value> = plans
            .iter()
            .map(|plan| {
                json!({
                    "path": plan.path.as_str(),
                    "parent": plan.parent.as_ref().map(|parent| parent.as_str()),
                    "execution": crate::report::listing::binding_label(plan.execution),
                    "declared_execution": crate::report::listing::binding_label(plan.domain.execution),
                    "units": plan.domain.units.len(),
                    "buses": plan.domain.buses.len(),
                    "boot_role": crate::report::listing::boot_role(plan),
                    "scope": scope_plan.domain_scope(&plan.path),
                })
            })
            .collect();
        let scopes: Vec<Value> = scope_plan
            .scopes()
            .iter()
            .map(|scope| {
                json!({
                    "id": scope.id(),
                    "mode": scope.mode().name(),
                    "origin": scope.origin().label(),
                    "state": scope.state().name(),
                    "domains": scope
                        .domains()
                        .iter()
                        .map(|path| path.as_str())
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let boundaries: Vec<Value> = expanded
            .boundaries
            .iter()
            .map(|boundary| {
                json!({
                    "id": boundary.id,
                    "kind": boundary.kind.name(),
                    "owner": boundary.owner.name(),
                    "declarative": boundary.declarative,
                    "sides": boundary
                        .sides
                        .iter()
                        .map(|side| {
                            json!({
                                "domain": side.domain,
                                "bus": side.bus,
                                "window_base": side.window_base,
                                "window_size": side.window_size,
                            })
                        })
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let power_grants: Vec<Value> = expanded
            .power_grants
            .iter()
            .map(|grant| {
                json!({
                    "boundary": grant.boundary,
                    "side": grant.side.name(),
                    "target": grant.target,
                    "actions": grant
                        .actions
                        .iter()
                        .map(|action| action.name())
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let boot_plan: Vec<Value> = asset_plan
            .domains
            .iter()
            .map(|domain| {
                json!({
                    "domain": domain.path.as_str(),
                    "role": domain.role.name(),
                    "execution": crate::report::listing::binding_label(domain.execution),
                    "boot_source": domain.boot_source.map(|source| source.name()),
                    "runnable": domain.runnable,
                    "reason": domain.reason,
                    "assets": domain
                        .assets
                        .iter()
                        .map(|asset| {
                            json!({
                                "kind": asset.kind.name(),
                                "declared_path": asset.declared_path,
                                "resolved_path": asset
                                    .resolved_path
                                    .as_ref()
                                    .map(|path| path.display().to_string()),
                                "addr": asset.addr,
                            })
                        })
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let summary = json!({
            "name": expanded.name,
            "domain_count": plans.len(),
            "scope_count": scope_plan.scopes().len(),
            "boundary_count": expanded.boundaries.len(),
            "power_grant_count": expanded.power_grants.len(),
            "boot_step_count": steps.len(),
            "domains": domains,
            "scopes": scopes,
            "boundaries": boundaries,
            "power_grants": power_grants,
            "boot_plan": boot_plan,
            "warnings": {
                "scopes": scope_plan.warnings(),
                "boot": asset_plan.warnings,
            },
        });
        return print_json(&summary);
    }

    println!(
        "Manifest '{}' ({} domain(s), {} boundary(ies), {} power grant(s), {} boot step(s))",
        expanded.name,
        plans.len(),
        expanded.boundaries.len(),
        expanded.power_grants.len(),
        steps.len()
    );
    crate::print_domains(&expanded, &plans, &scope_plan, false);
    crate::print_scopes(&expanded, &plans, &scope_plan);
    crate::print_boundaries(&expanded, &plans);
    crate::report::listing::print_power_domains(&expanded, &plans, &scope_plan);
    crate::print_boot_plan(&asset_plan, &expanded.name, steps);
    Ok(())
}

/// `rhetsim validate <source> [--json]`.
pub(crate) fn validate_command(parsed: &ParsedArgs, binary: Binary) -> Result<(), CliError> {
    let source_arg = subcommand_source(parsed, "validate", binary)?;
    reject_run_only_flags(parsed, "validate")?;
    let mut resolved = load_source(source_arg)?;
    crate::frontend::apply_document_overrides(&mut resolved.document, parsed)?;
    let expanded = expand_source(&resolved.document)?;
    let catalog = crate::catalog()?;
    let report = rhetsim_manifest::Validator::new()
        .validate_expanded_with_catalog(&expanded, &catalog)
        .map_err(|error| runtime_error(format!("Validation failed: {error}")))?;
    if !report.errors.is_empty() {
        return Err(runtime_error(format!(
            "invalid manifest '{}': {}",
            expanded.name,
            report.errors.join("; ")
        )));
    }
    if parsed.flag("--json") {
        let summary = json!({
            "name": expanded.name,
            "valid": true,
            "domains": expanded.domains.len(),
            "boundaries": expanded.boundaries.len(),
            "warnings": report.warnings,
        });
        return print_json(&summary);
    }
    println!(
        "valid: {} ({} domain(s), {} boundary(ies), {} warning(s))",
        expanded.name,
        expanded.domains.len(),
        expanded.boundaries.len(),
        report.warnings.len()
    );
    for warning in &report.warnings {
        println!("warning: {warning}");
    }
    Ok(())
}

fn value_field(section: Option<&Value>, key: &str) -> String {
    match section.and_then(|value| value.get(key)) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => "-".to_string(),
    }
}

fn verify_artifacts(document: &Value, evidence_path: &Path) -> Result<usize, CliError> {
    let root = evidence_path.parent().unwrap_or_else(|| Path::new("."));
    let observed: BTreeMap<&str, &Value> = document
        .pointer("/observed/artifacts")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let path = entry.get("path")?.as_str()?;
                    Some((path, entry))
                })
                .collect()
        })
        .unwrap_or_default();
    let artifacts = document
        .get("artifacts")
        .and_then(Value::as_array)
        .ok_or_else(|| runtime_error("evidence is missing artifacts list"))?;
    for artifact in artifacts {
        let relative = artifact
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| runtime_error("evidence artifact is missing path"))?;
        let relative_path = Path::new(relative);
        if relative_path.is_absolute()
            || relative_path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(runtime_error(format!(
                "evidence artifact path '{relative}' escapes the bundle"
            )));
        }
        let expected = observed.get(relative).copied().unwrap_or(artifact);
        let bytes = expected
            .get("bytes")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                runtime_error(format!("evidence artifact '{relative}' is missing bytes"))
            })?;
        let sha = expected
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                runtime_error(format!("evidence artifact '{relative}' is missing sha256"))
            })?;
        let full = root.join(relative_path);
        let data = std::fs::read(&full)
            .map_err(|error| runtime_error(format!("evidence artifact '{relative}': {error}")))?;
        if data.len() as u64 != bytes {
            return Err(runtime_error(format!(
                "evidence artifact '{relative}' size mismatch: expected {bytes}, actual {}",
                data.len()
            )));
        }
        let actual = rhetsim_core::digest::sha256_prefixed(&data);
        if actual != sha {
            return Err(runtime_error(format!(
                "evidence artifact '{relative}' sha256 mismatch: expected {sha}, actual {actual}"
            )));
        }
    }
    Ok(artifacts.len())
}

/// `rhetsim evidence show <run-dir> [--json]`.
pub(crate) fn evidence_command(parsed: &ParsedArgs, binary: Binary) -> Result<(), CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some("evidence"));
    let Some(subcommand) = positionals.get(1) else {
        return Err(usage_error(format!(
            "missing evidence command (usage: {} evidence show <run-dir> [--json])",
            binary.key()
        )));
    };
    if subcommand != "show" {
        return Err(usage_error(format!(
            "unknown evidence command '{subcommand}' (expected show)"
        )));
    }
    let Some(target) = positionals.get(2) else {
        return Err(usage_error(format!(
            "missing evidence run directory (usage: {} evidence show <run-dir> [--json])",
            binary.key()
        )));
    };
    if let Some(extra) = positionals.get(3) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for evidence show"
        )));
    }
    reject_run_only_flags(parsed, "evidence show")?;
    let target = Path::new(target);
    let evidence_path = if target.is_dir() {
        target.join("evidence.json")
    } else {
        target.to_path_buf()
    };
    if !evidence_path.is_file() {
        return Err(runtime_error(format!(
            "evidence file not found: {}",
            evidence_path.display()
        )));
    }
    let evidence = ReplayEvidence::load(&evidence_path)
        .map_err(|error| runtime_error(format!("evidence: {error}")))?;
    let text = std::fs::read_to_string(&evidence_path)
        .map_err(|error| runtime_error(format!("read evidence: {error}")))?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| runtime_error(format!("parse evidence: {error}")))?;
    let artifact_count = verify_artifacts(&document, &evidence_path)?;

    if parsed.flag("--json") {
        let summary = json!({
            "evidence": evidence_path.display().to_string(),
            "schema_version": evidence.schema_version,
            "complete": evidence.complete,
            "replayable": evidence.replayable,
            "digest": evidence.evidence_digest,
            "digest_verified": true,
            "manifest": document.get("manifest").cloned().unwrap_or(Value::Null),
            "replay": document.get("replay").cloned().unwrap_or(Value::Null),
            "session": document.get("session").cloned().unwrap_or(Value::Null),
            "checker": document.get("checker").cloned().unwrap_or(Value::Null),
            "metrics": document.get("metrics").cloned().unwrap_or(Value::Null),
            "timeline": document.get("timeline").cloned().unwrap_or(Value::Null),
            "commands": document.get("commands").cloned().unwrap_or(json!([])),
            "artifact_count": artifact_count,
            "artifacts_verified": true,
        });
        return print_json(&summary);
    }

    let status = if evidence.complete {
        "complete"
    } else {
        "partial"
    };
    println!("Evidence: {}", evidence_path.display());
    println!(
        "  status: {status} (complete={}, replayable={})",
        evidence.complete, evidence.replayable
    );
    println!("  digest: {} (verified)", evidence.evidence_digest);
    println!(
        "  manifest: {} (source={}, digest={})",
        evidence.manifest_name,
        evidence.source.as_deref().unwrap_or("-"),
        evidence.manifest_digest.as_deref().unwrap_or("-")
    );
    println!(
        "  replay: backend={} seed={} checker_mode={}",
        evidence.backend.as_deref().unwrap_or("-"),
        evidence.seed,
        evidence.checker_mode.as_deref().unwrap_or("-")
    );
    let session = document.get("session");
    println!(
        "  session: state={} exit={} steps={} simulated_ns={} commands={}",
        value_field(session, "state"),
        value_field(session, "exit_status"),
        value_field(session, "steps"),
        value_field(session, "simulated_ns"),
        value_field(session, "command_count")
    );
    let checker = document.get("checker");
    println!(
        "  checker: mode={} status={} violations={}",
        value_field(checker, "mode"),
        value_field(checker, "status"),
        value_field(checker, "violations")
    );
    let metrics = document.get("metrics");
    println!(
        "  metrics: units={} descriptors={} canonical_samples={} observed_samples={} digest={}",
        value_field(metrics, "units"),
        value_field(metrics, "descriptors"),
        value_field(metrics, "canonical_samples"),
        value_field(metrics, "observed_samples"),
        value_field(metrics, "digest")
    );
    let timeline = document.get("timeline");
    println!(
        "  timeline: events={} canonical={} observed={} digest={}",
        value_field(timeline, "events"),
        value_field(timeline, "canonical"),
        value_field(timeline, "observed"),
        value_field(timeline, "digest")
    );
    println!("  artifacts: {artifact_count} verified");
    Ok(())
}
