//! Component authoring commands: `component new` and `conformance`.

use crate::cli::args::ParsedArgs;
use crate::cli::{runtime_error, usage_error, CliError};
use crate::subcommands::{reject_inspection_flags, reject_run_only_flags};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

const TEMPLATE_CARGO: &str = include_str!("../../../templates/timer/Cargo.toml");
const TEMPLATE_README: &str = include_str!("../../../templates/timer/README.md");
const TEMPLATE_LIB: &str = include_str!("../../../templates/timer/src/lib.rs");
const TEMPLATE_CONFORMANCE: &str = include_str!("../../../templates/timer/tests/conformance.rs");
const TEMPLATE_MANIFEST: &str = include_str!("../../../templates/timer/tests/manifest.rs");

fn validate_component_name(name: &str) -> Result<(), CliError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(usage_error("component name is empty"));
    };
    if !first.is_ascii_lowercase() {
        return Err(usage_error(format!(
            "invalid component name '{name}': must start with a lowercase ASCII letter"
        )));
    }
    if let Some(last) = name.chars().last() {
        if !last.is_ascii_alphanumeric() {
            return Err(usage_error(format!(
                "invalid component name '{name}': must end with an ASCII letter or digit"
            )));
        }
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
    {
        return Err(usage_error(format!(
            "invalid component name '{name}': use lowercase ASCII letters, digits, '-' or '_'"
        )));
    }
    Ok(())
}

fn simulator_root() -> Option<PathBuf> {
    let valid = |path: &Path| path.join("foundation/rhetsim-kit/Cargo.toml").is_file();
    if let Some(path) = std::env::var_os(rhetsim_core::diag::env::SRC) {
        let path = PathBuf::from(path);
        if valid(&path) {
            return Some(path);
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir.parent().and_then(Path::parent) {
        if valid(root) {
            return Some(root.to_path_buf());
        }
    }
    let cwd = std::env::current_dir().ok()?;
    for ancestor in cwd.ancestors() {
        if valid(ancestor) {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn replace_template(text: &str, name: &str, ident: &str, root: &Path) -> String {
    let text = text
        .replace("component-timer", name)
        .replace("component_timer", ident);
    let component = root.join("foundation/rhetsim-kit");
    let conformance = root.join("simulator/rhetsim-component-conformance");
    let manifest = root.join("simulator/rhetsim-manifest");
    text.replace(
        "path = \"../../foundation/rhetsim-kit\"",
        &format!("path = \"{}\"", component.display()),
    )
    .replace(
        "path = \"../../simulator/rhetsim-component-conformance\"",
        &format!("path = \"{}\"", conformance.display()),
    )
    .replace(
        "path = \"../../simulator/rhetsim-manifest\"",
        &format!("path = \"{}\"", manifest.display()),
    )
}

/// `rhetsim component new <name> [--dir <path>]`.
pub(crate) fn component_command(parsed: &ParsedArgs) -> Result<(), CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some("component"));
    let Some(subcommand) = positionals.get(1) else {
        return Err(usage_error(format!(
            "missing component command (usage: {} component new <name> [--dir <path>])",
            parsed.program()
        )));
    };
    if subcommand != "new" {
        return Err(usage_error(format!(
            "unknown component command '{subcommand}' (expected new)"
        )));
    }
    let Some(name) = positionals.get(2) else {
        return Err(usage_error(format!(
            "missing component name (usage: {} component new <name> [--dir <path>])",
            parsed.program()
        )));
    };
    if let Some(extra) = positionals.get(3) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for component new"
        )));
    }
    reject_run_only_flags(parsed, "component new")?;
    reject_inspection_flags(parsed, "component new")?;
    if parsed.flag("--json") {
        return Err(usage_error("--json is not supported for component new"));
    }
    validate_component_name(name)?;
    let root = simulator_root().ok_or_else(|| {
        runtime_error(
            "cannot locate the RhetSim source tree for template path dependencies; set RHETSIM_SRC",
        )
    })?;
    let target = parsed
        .str("--dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(name.to_string()));
    if target.exists() {
        return Err(runtime_error(format!(
            "target directory '{}' already exists",
            target.display()
        )));
    }
    let ident = name.replace('-', "_");
    let source = |template: &str| replace_template(template, name, &ident, &root);
    std::fs::create_dir_all(target.join("src"))
        .and_then(|_| std::fs::create_dir_all(target.join("tests")))
        .map_err(|error| {
            runtime_error(format!(
                "create component directory '{}': {error}",
                target.display()
            ))
        })?;
    for (relative, contents) in [
        ("Cargo.toml", source(TEMPLATE_CARGO)),
        ("README.md", source(TEMPLATE_README)),
        ("src/lib.rs", source(TEMPLATE_LIB)),
        ("tests/conformance.rs", source(TEMPLATE_CONFORMANCE)),
        ("tests/manifest.rs", source(TEMPLATE_MANIFEST)),
    ] {
        let path = target.join(relative);
        std::fs::write(&path, contents)
            .map_err(|error| runtime_error(format!("write '{}': {error}", path.display())))?;
    }
    println!("created component '{name}' at {}", target.display());
    Ok(())
}

fn read_reports(dir: &Path) -> Result<Vec<Value>, CliError> {
    let mut files = Vec::new();
    let entries = std::fs::read_dir(dir)
        .map_err(|error| runtime_error(format!("read conformance report dir: {error}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with("-conformance.json") {
            continue;
        }
        files.push((name.to_string(), path));
    }
    files.sort();
    let mut reports = Vec::new();
    for (name, path) in files {
        let text = std::fs::read_to_string(&path).map_err(|error| {
            runtime_error(format!(
                "read conformance report '{}': {error}",
                path.display()
            ))
        })?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            runtime_error(format!(
                "parse conformance report '{}': {error}",
                path.display()
            ))
        })?;
        reports.push(json!({
            "file": name,
            "report": value,
        }));
    }
    Ok(reports)
}

fn tail(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max {
        return trimmed.to_string();
    }
    let start = (trimmed.len() - max..=trimmed.len())
        .find(|&index| trimmed.is_char_boundary(index))
        .unwrap_or(trimmed.len());
    format!("...{}", &trimmed[start..])
}

fn clear_reports(dir: &Path) -> Result<(), CliError> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        runtime_error(format!(
            "read conformance report dir '{}': {error}",
            dir.display()
        ))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("-conformance.json"))
        {
            std::fs::remove_file(&path).map_err(|error| {
                runtime_error(format!(
                    "remove stale conformance report '{}': {error}",
                    path.display()
                ))
            })?;
        }
    }
    Ok(())
}

fn cleanup_reports(dir: &Path, temporary: bool) {
    if temporary {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// `rhetsim conformance <path> [--json]`.
pub(crate) fn conformance_command(parsed: &ParsedArgs) -> Result<(), CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some("conformance"));
    let path_arg = positionals.get(1).map(String::as_str).unwrap_or(".");
    if let Some(extra) = positionals.get(2) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for conformance"
        )));
    }
    reject_run_only_flags(parsed, "conformance")?;
    reject_inspection_flags(parsed, "conformance")?;
    let dir = PathBuf::from(path_arg);
    if !dir.is_dir() {
        return Err(runtime_error(format!(
            "conformance path '{}' is not a directory",
            dir.display()
        )));
    }
    let manifest = dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(runtime_error(format!(
            "missing Cargo.toml in conformance path '{}'",
            dir.display()
        )));
    }
    let (report_dir, temporary) = match std::env::var_os(rhetsim_core::diag::env::CONFORMANCE_DIR) {
        Some(path) => (PathBuf::from(path), false),
        None => {
            let pid = std::process::id();
            let dir = std::env::temp_dir().join(format!("rhetsim-conformance-{pid}"));
            let _ = std::fs::remove_dir_all(&dir);
            (dir, true)
        }
    };
    std::fs::create_dir_all(&report_dir).map_err(|error| {
        runtime_error(format!(
            "create conformance report dir '{}': {error}",
            report_dir.display()
        ))
    })?;
    clear_reports(&report_dir)?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .current_dir(&dir)
        .arg("test")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--test")
        .arg("conformance")
        .env("RHETSIM_CONFORMANCE_DIR", &report_dir)
        .output()
        .map_err(|error| {
            let _ = if temporary {
                std::fs::remove_dir_all(&report_dir)
            } else {
                Ok(())
            };
            runtime_error(format!("run cargo for '{}': {error}", dir.display()))
        })?;
    if !output.status.success() {
        cleanup_reports(&report_dir, temporary);
        let mut detail = String::new();
        detail.push_str(&String::from_utf8_lossy(&output.stdout));
        detail.push_str(&String::from_utf8_lossy(&output.stderr));
        let exit = output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_string());
        return Err(runtime_error(format!(
            "conformance failed for '{}' (exit {exit}): {}",
            dir.display(),
            tail(&detail, 2000)
        )));
    }
    let reports = read_reports(&report_dir)?;
    cleanup_reports(&report_dir, temporary);
    if reports.is_empty() {
        return Err(runtime_error(format!(
            "conformance for '{}' produced no '*conformance.json' reports",
            dir.display()
        )));
    }
    let passed = reports
        .iter()
        .all(|entry| entry["report"]["passed"].as_bool().unwrap_or(false));
    if parsed.flag("--json") {
        let summary = json!({
            "path": dir.display().to_string(),
            "passed": passed,
            "report_count": reports.len(),
            "reports": reports,
        });
        let text = serde_json::to_string_pretty(&summary)
            .map_err(|error| runtime_error(format!("serialize JSON: {error}")))?;
        println!("{text}");
    } else {
        println!(
            "conformance: {} ('{}', {} report(s))",
            if passed { "passed" } else { "failed" },
            dir.display(),
            reports.len()
        );
        for entry in &reports {
            println!(
                "  {}: {}",
                entry["file"].as_str().unwrap_or(""),
                entry["report"]["kind"].as_str().unwrap_or("-")
            );
        }
    }
    if passed {
        Ok(())
    } else {
        Err(runtime_error(format!(
            "conformance reports failed for '{}'",
            dir.display()
        )))
    }
}
