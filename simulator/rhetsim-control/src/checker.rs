//! Checker bundle for the A6 evidence bundle (CK1).
//!
//! `checker.json` records the effective mode, every access violation and the
//! rule-grouped [`ViolationSummary`].  `Fail` violations make the bundle fail;
//! `Warn` records violations and still passes; `Off` records no checks.

use crate::evidence::{canonical_sha256, EVIDENCE_DIGEST_ALG};
use rhetsim_core::checker::{Checker, CheckerMode, Violation, ViolationSummary};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::mem::{MemAccessKind, MemAccessSize};
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::conformance::{
    compare_cross_model_observations, cross_model_applied_rules, CrossModelObservation,
};
use serde_json::{json, Value};
use std::sync::Mutex;

/// Checker bundle schema version.
pub const CHECKER_SCHEMA_VERSION: u32 = 1;

/// Checker snapshot written to `checker.json`.
#[derive(Clone, Debug)]
pub struct CheckerBundle {
    document: Value,
    mode: CheckerMode,
    passed: bool,
    total: usize,
    summary: ViolationSummary,
}

/// Convert cross-model comparison findings into checker violations.
///
/// The same A2 rules used by component conformance (`canonical_event`,
/// `invariant_metric`, `metric_tolerance`) are reported through the standard
/// [`Violation`] surface so `checker.json`, `Fail` gating and evidence
/// summaries treat them uniformly with memory-access checks.
pub fn cross_model_violations(observations: &[CrossModelObservation]) -> Vec<Violation> {
    compare_cross_model_observations(observations)
        .into_iter()
        .map(|finding| Violation {
            rule: finding.rule.name(),
            addr: 0,
            size: MemAccessSize::U32,
            kind: MemAccessKind::Read,
            initiator: 0,
            detail: finding.detail,
        })
        .collect()
}

/// Cross-model check summary recorded in `checker.json`.
#[derive(Clone, Debug)]
pub struct CrossModelSummary {
    /// Model names compared, in pass order.
    pub models: Vec<String>,
    /// A2 rules applied (stable checker rule names).
    pub rules: Vec<&'static str>,
}

/// Checker adapter for functional/performance cross-model validation.
pub struct CrossModelChecker {
    mode: CheckerMode,
    violations: Mutex<Vec<Violation>>,
}

impl CrossModelChecker {
    /// Create a cross-model checker in `mode`.
    pub fn new(mode: CheckerMode) -> Self {
        Self {
            mode,
            violations: Mutex::new(Vec::new()),
        }
    }

    /// Compare model observations, record violations and fail in `Fail` mode.
    pub fn check(&self, observations: &[CrossModelObservation]) -> OmniResult<()> {
        if self.mode == CheckerMode::Off {
            return Ok(());
        }
        let violations = cross_model_violations(observations);
        for violation in &violations {
            Checker::record(self, violation.clone());
        }
        if self.mode == CheckerMode::Fail {
            if let Some(first) = violations.first() {
                return Err(OmniError::CheckerViolation(format!("cross-model: {first}")));
            }
        }
        Ok(())
    }
}

impl Checker for CrossModelChecker {
    fn mode(&self) -> CheckerMode {
        self.mode
    }

    fn record(&self, violation: Violation) {
        self.violations.lock_or_recover().push(violation);
    }

    fn violations(&self) -> Vec<Violation> {
        self.violations.lock_or_recover().clone()
    }
}

/// Summary of the A2 rules applied to a cross-model comparison.
pub fn cross_model_summary(observations: &[CrossModelObservation]) -> CrossModelSummary {
    CrossModelSummary {
        models: observations
            .iter()
            .map(|observation| {
                if observation.unit.is_empty() {
                    observation.model.clone()
                } else {
                    format!("{}:{}", observation.unit, observation.model)
                }
            })
            .collect(),
        rules: cross_model_applied_rules(observations)
            .into_iter()
            .map(|rule| rule.name())
            .collect(),
    }
}

/// Stable mode name (`off`, `warn`, `fail`).
pub fn mode_name(mode: CheckerMode) -> &'static str {
    match mode {
        CheckerMode::Off => "off",
        CheckerMode::Warn => "warn",
        CheckerMode::Fail => "fail",
    }
}

fn size_bytes(size: MemAccessSize) -> u64 {
    size as u64
}

fn kind_name(kind: MemAccessKind) -> &'static str {
    match kind {
        MemAccessKind::Read => "read",
        MemAccessKind::Write => "write",
        MemAccessKind::Execute => "execute",
    }
}

impl CheckerBundle {
    /// Build a checker bundle from recorded violations.
    pub fn from_violations(mode: CheckerMode, violations: Vec<Violation>) -> Self {
        Self::from_violations_with_cross_model(mode, violations, None)
    }

    /// Build a checker bundle including the cross-model summary section.
    pub fn from_violations_with_cross_model(
        mode: CheckerMode,
        violations: Vec<Violation>,
        cross_model: Option<CrossModelSummary>,
    ) -> Self {
        let violations = if mode == CheckerMode::Off {
            Vec::new()
        } else {
            violations
        };
        let summary = ViolationSummary::from_violations(&violations);
        let total = summary.total;
        let passed = !(mode == CheckerMode::Fail && total > 0);
        let status = if passed { "passed" } else { "failed" };
        let violations_json: Vec<Value> = violations
            .iter()
            .map(|violation| {
                json!({
                    "rule": violation.rule,
                    "addr": violation.addr,
                    "size": size_bytes(violation.size),
                    "kind": kind_name(violation.kind),
                    "initiator": violation.initiator,
                    "detail": violation.detail,
                })
            })
            .collect();
        let by_rule: Vec<Value> = summary
            .by_rule
            .iter()
            .map(|(rule, count)| json!({ "rule": rule, "count": count }))
            .collect();
        let mut body = json!({
            "schema_version": CHECKER_SCHEMA_VERSION,
            "mode": mode_name(mode),
            "checked": mode != CheckerMode::Off,
            "passed": passed,
            "status": status,
            "violations": violations_json,
            "summary": {
                "total": summary.total,
                "by_rule": by_rule,
            },
        });
        if let Some(cross) = cross_model {
            body["cross_model"] = json!({
                "models": cross.models,
                "rules": cross.rules,
            });
        }
        let digest = canonical_sha256(&body);
        let mut document = body;
        if let Some(object) = document.as_object_mut() {
            object.insert("digest_alg".to_string(), json!(EVIDENCE_DIGEST_ALG));
            object.insert("digest".to_string(), json!(digest));
        }
        Self {
            document,
            mode,
            passed,
            total,
            summary,
        }
    }

    /// An empty `Off` bundle.
    pub fn off() -> Self {
        Self::from_violations(CheckerMode::Off, Vec::new())
    }

    /// The checker JSON document.
    pub fn document(&self) -> &Value {
        &self.document
    }

    /// Pretty JSON representation written to `checker.json`.
    pub fn to_json_pretty(&self) -> String {
        let mut text =
            serde_json::to_string_pretty(&self.document).unwrap_or_else(|_| "{}".to_string());
        text.push('\n');
        text
    }

    /// Effective checker mode.
    pub fn mode(&self) -> CheckerMode {
        self.mode
    }

    /// Stable mode name.
    pub fn mode_name(&self) -> &'static str {
        mode_name(self.mode)
    }

    /// Whether the checker gate passed.
    pub fn passed(&self) -> bool {
        self.passed
    }

    /// Whether the checker gate failed (`Fail` mode with violations).
    pub fn failed(&self) -> bool {
        !self.passed
    }

    /// `passed` or `failed`.
    pub fn status(&self) -> &'static str {
        if self.passed {
            "passed"
        } else {
            "failed"
        }
    }

    /// Total recorded violations.
    pub fn total(&self) -> usize {
        self.total
    }

    /// Violation summary grouped by rule.
    pub fn summary(&self) -> &ViolationSummary {
        &self.summary
    }

    /// Summary as a JSON object (used by evidence.json).
    pub fn summary_json(&self) -> Value {
        json!({
            "total": self.summary.total,
            "by_rule": self
                .summary
                .by_rule
                .iter()
                .map(|(rule, count)| json!({ "rule": rule, "count": count }))
                .collect::<Vec<_>>(),
        })
    }
}
