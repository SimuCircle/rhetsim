//! IP package conformance report generation and verification.

use super::manifest::validate_rel_path;
use super::model::{InstalledRecord, IpClassRecord, IpClassSpec, IpError, IpManifest};
use rhetsim_component_conformance::Conformance;
use rhetsim_core::digest::sha256_prefixed;
use rhetsim_plugin_host::LoadedPlugin;
use std::fs;
use std::path::Path;

pub(crate) struct GeneratedReport {
    kind: String,
    json_rel: String,
    json_text: String,
    markdown_rel: String,
    markdown_text: String,
}

fn config_for_class(root: &Path, class: &IpClassSpec) -> Result<serde_json::Value, IpError> {
    let Some(relative) = &class.config else {
        return Ok(serde_json::json!({}));
    };
    validate_rel_path(relative, "class config path")?;
    let path = root.join(relative);
    let metadata = fs::symlink_metadata(&path).map_err(|error| {
        IpError::Package(format!(
            "class '{}' config '{}': {error}",
            class.kind,
            path.display()
        ))
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(IpError::Package(format!(
            "class '{}' config '{}' is not a regular file",
            class.kind,
            path.display()
        )));
    }
    let text = fs::read_to_string(&path)?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        IpError::Package(format!(
            "class '{}' config '{}': invalid JSON: {error}",
            class.kind,
            path.display()
        ))
    })?;
    Ok(value)
}

pub(crate) fn run_conformance(
    root: &Path,
    manifest: &IpManifest,
    plugin: &LoadedPlugin,
) -> Result<Vec<GeneratedReport>, IpError> {
    let mut reports = Vec::with_capacity(manifest.classes.len());
    for spec in &manifest.classes {
        let Some(class) = plugin.class(spec.kind.as_str()) else {
            return Err(IpError::Package(format!(
                "plugin does not export declared class '{}'",
                spec.kind
            )));
        };
        let config = config_for_class(root, spec)?;
        let report = Conformance::new(class.clone()).config(config).run();
        let json_text = report.to_json();
        if !report.passed() {
            let failures: Vec<String> = report
                .cases
                .iter()
                .filter(|case| !case.ok)
                .map(|case| format!("{}: {}", case.name, case.detail))
                .collect();
            return Err(IpError::Package(format!(
                "conformance failed for class '{}': {}",
                spec.kind,
                failures.join("; ")
            )));
        }
        reports.push(GeneratedReport {
            kind: spec.kind.clone(),
            json_rel: format!("conformance/generated/{}-conformance.json", spec.kind),
            json_text,
            markdown_rel: format!("conformance/generated/{}-conformance.md", spec.kind),
            markdown_text: report.to_markdown(),
        });
    }
    Ok(reports)
}

pub(crate) fn write_generated_reports(
    root: &Path,
    reports: &[GeneratedReport],
) -> Result<Vec<IpClassRecord>, IpError> {
    let mut records = Vec::with_capacity(reports.len());
    for report in reports {
        let json_path = root.join(&report.json_rel);
        let markdown_path = root.join(&report.markdown_rel);
        if let Some(parent) = json_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&json_path, report.json_text.as_bytes())?;
        fs::write(&markdown_path, report.markdown_text.as_bytes())?;
        records.push(IpClassRecord {
            kind: report.kind.clone(),
            conformance_json: report.json_rel.clone(),
            conformance_json_digest: sha256_prefixed(report.json_text.as_bytes()),
            conformance_markdown: report.markdown_rel.clone(),
            conformance_markdown_digest: sha256_prefixed(report.markdown_text.as_bytes()),
        });
    }
    Ok(records)
}

pub(super) fn verify_conformance(root: &Path, record: &InstalledRecord) -> Result<(), IpError> {
    for class in &record.classes {
        validate_rel_path(&class.conformance_json, "conformance JSON path")?;
        validate_rel_path(&class.conformance_markdown, "conformance Markdown path")?;
        let json_path = root.join(&class.conformance_json);
        let json_bytes = fs::read(&json_path).map_err(|error| {
            IpError::Package(format!(
                "read conformance report '{}': {error}",
                json_path.display()
            ))
        })?;
        let json_digest = sha256_prefixed(&json_bytes);
        if json_digest != class.conformance_json_digest {
            return Err(IpError::Package(format!(
                "conformance report '{}' digest mismatch (expected {}, got {})",
                class.conformance_json, class.conformance_json_digest, json_digest
            )));
        }
        let report: serde_json::Value = serde_json::from_slice(&json_bytes).map_err(|error| {
            IpError::Package(format!(
                "parse conformance report '{}': {error}",
                class.conformance_json
            ))
        })?;
        if report.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(IpError::Package(format!(
                "conformance report for class '{}' did not pass",
                class.kind
            )));
        }
        if report.get("kind").and_then(serde_json::Value::as_str) != Some(class.kind.as_str()) {
            return Err(IpError::Package(format!(
                "conformance report '{}' is for a different class",
                class.conformance_json
            )));
        }
        let markdown_path = root.join(&class.conformance_markdown);
        let markdown_bytes = fs::read(&markdown_path).map_err(|error| {
            IpError::Package(format!(
                "read conformance report '{}': {error}",
                markdown_path.display()
            ))
        })?;
        let markdown_digest = sha256_prefixed(&markdown_bytes);
        if markdown_digest != class.conformance_markdown_digest {
            return Err(IpError::Package(format!(
                "conformance report '{}' digest mismatch (expected {}, got {})",
                class.conformance_markdown, class.conformance_markdown_digest, markdown_digest
            )));
        }
    }
    Ok(())
}
