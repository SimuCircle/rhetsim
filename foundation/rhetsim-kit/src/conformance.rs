//! Pure Component Kit conformance report and class checks.
//!
//! These types and checks depend only on the component model: report
//! serialization, metadata/model declaration validation and typed config
//! validation. Realization-based checks (MMIO/IRQ/DMA, fidelity resolution,
//! multi-instance behavior) live in the conformance harness in the simulator
//! layer because they require the Realizer.

use crate::class::ComponentClass;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One case result.
#[derive(Debug, Clone)]
pub struct CaseResult {
    /// Case name.
    pub name: String,
    /// Whether the case passed.
    pub ok: bool,
    /// Failure detail, empty on success.
    pub detail: String,
}

/// Conformance results for one component kind.
#[derive(Debug, Clone)]
pub struct ConformanceReport {
    /// Component kind.
    pub kind: String,
    /// Case results in execution order.
    pub cases: Vec<CaseResult>,
}

impl ConformanceReport {
    /// Start an empty report.
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            cases: Vec::new(),
        }
    }

    /// Record one case.
    pub fn add(&mut self, name: &str, result: Result<(), String>) {
        let (ok, detail) = match result {
            Ok(()) => (true, String::new()),
            Err(detail) => (false, detail),
        };
        self.cases.push(CaseResult {
            name: name.to_string(),
            ok,
            detail,
        });
    }

    /// Whether every case passed.
    pub fn passed(&self) -> bool {
        self.cases.iter().all(|case| case.ok)
    }

    /// One-line summary.
    pub fn summary(&self) -> String {
        let passed = self.cases.iter().filter(|case| case.ok).count();
        format!(
            "conformance {}: {}/{} passed",
            self.kind,
            passed,
            self.cases.len()
        )
    }

    /// Panic with the failure list when the report is not clean.
    pub fn assert_ok(self) {
        if self.passed() {
            return;
        }
        let failures: Vec<String> = self
            .cases
            .iter()
            .filter(|case| !case.ok)
            .map(|case| format!("{}: {}", case.name, case.detail))
            .collect();
        panic!("conformance {} failed:\n{}", self.kind, failures.join("\n"));
    }

    /// Write JSON/Markdown evidence when `RHETSIM_CONFORMANCE_DIR` is set.
    pub fn write(&self) -> Option<PathBuf> {
        let dir = std::env::var_os("RHETSIM_CONFORMANCE_DIR")?;
        let dir = Path::new(&dir);
        if let Err(error) = std::fs::create_dir_all(dir) {
            eprintln!("conformance: cannot create {}: {error}", dir.display());
            return None;
        }
        let json = self.to_json();
        let json_path = dir.join(format!("{}-conformance.json", self.kind));
        let md_path = dir.join(format!("{}-conformance.md", self.kind));
        if let Err(error) = std::fs::write(&json_path, json) {
            eprintln!("conformance: cannot write {}: {error}", json_path.display());
            return None;
        }
        let md = self.to_markdown();
        if let Err(error) = std::fs::write(&md_path, md) {
            eprintln!("conformance: cannot write {}: {error}", md_path.display());
            return None;
        }
        Some(json_path)
    }

    /// Canonical JSON with a deterministic digest.
    pub fn to_json(&self) -> String {
        let cases: Vec<serde_json::Value> = self
            .cases
            .iter()
            .map(|case| {
                serde_json::json!({
                    "name": case.name,
                    "ok": case.ok,
                    "detail": case.detail,
                })
            })
            .collect();
        let mut payload = serde_json::json!({
            "kind": self.kind,
            "passed": self.passed(),
            "cases": cases,
        });
        let canonical = serde_json::to_string(&payload).expect("canonical json");
        let mut digest = 0xCBF29CE484222325u64;
        for byte in canonical.as_bytes() {
            digest ^= u64::from(*byte);
            digest = digest.wrapping_mul(0x100000001B3);
        }
        payload["digest"] = serde_json::Value::String(format!("fnv1a64:{digest:016x}"));
        serde_json::to_string_pretty(&payload).expect("report json") + "\n"
    }

    /// Markdown evidence.
    pub fn to_markdown(&self) -> String {
        let mut lines = vec![
            format!("# Conformance: {}", self.kind),
            String::new(),
            format!(
                "- result: **{}**",
                if self.passed() { "passed" } else { "failed" }
            ),
            String::new(),
            "| Case | Result | Detail |".to_string(),
            "|---|---|---|".to_string(),
        ];
        for case in &self.cases {
            lines.push(format!(
                "| `{}` | {} | {} |",
                case.name,
                if case.ok { "passed" } else { "failed" },
                case.detail.replace('|', "\\|")
            ));
        }
        lines.push(String::new());
        lines.join("\n")
    }
}

pub fn check_metadata(class: &ComponentClass) -> Result<(), String> {
    if class.kind.is_empty() {
        return Err("kind is empty".to_string());
    }
    if class.version.is_empty() {
        return Err("version is empty".to_string());
    }
    if class.fidelities.is_empty() {
        return Err("no fidelity levels declared".to_string());
    }
    if !class.fidelities.contains(&class.default_fidelity()) {
        return Err("default fidelity is not declared".to_string());
    }
    if let Some(schema) = &class.schema_json {
        if !schema.is_object() {
            return Err("config schema is not an object".to_string());
        }
    }
    Ok(())
}

pub fn check_models(class: &ComponentClass) -> Result<(), String> {
    let mut levels = Vec::new();
    for model in &class.models {
        if model.name.is_empty() {
            return Err("model name is empty".to_string());
        }
        if !class.fidelities.contains(&model.fidelity) {
            return Err(format!(
                "model '{}' uses undeclared fidelity '{}'",
                model.name,
                model.fidelity.name()
            ));
        }
        if levels.contains(&model.fidelity) {
            return Err(format!(
                "duplicate model for fidelity '{}'",
                model.fidelity.name()
            ));
        }
        levels.push(model.fidelity);
    }
    if !class.models.is_empty() {
        for level in &class.fidelities {
            if !levels.contains(level) {
                return Err(format!(
                    "models do not cover declared fidelity '{}'",
                    level.name()
                ));
            }
        }
    }
    for level in class.model_factories.keys() {
        if !class.fidelities.contains(level) {
            return Err(format!(
                "model factory uses undeclared fidelity '{}'",
                level.name()
            ));
        }
    }
    Ok(())
}

pub fn check_config(class: &ComponentClass, config: &Value) -> Result<(), String> {
    let empty = Value::Object(serde_json::Map::new());
    let config = if config.is_null() { &empty } else { config };
    class
        .validate_config_value(config)
        .map_err(|error| format!("config rejected: {error}"))?;
    if let Some(schema) = &class.schema_json {
        if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
            let mut unknown = config.as_object().cloned().unwrap_or_default();
            unknown.insert("conformance_unknown".to_string(), Value::from(1));
            if class.validate_config_value(&Value::Object(unknown)).is_ok() {
                return Err("unknown config field was accepted".to_string());
            }
        }
    }
    Ok(())
}
