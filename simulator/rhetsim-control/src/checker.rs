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
    compare_cross_model_observations, CrossModelObservation, CrossModelRule,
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
            .map(|observation| observation.model.clone())
            .collect(),
        rules: vec![
            CrossModelRule::CanonicalEvent.name(),
            CrossModelRule::InvariantMetric.name(),
            CrossModelRule::MetricTolerance.name(),
        ],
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

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::mem::{MemAccessKind, MemAccessSize};

    fn violation(rule: &'static str, addr: u64) -> Violation {
        Violation {
            rule,
            addr,
            size: MemAccessSize::U32,
            kind: MemAccessKind::Read,
            initiator: 3,
            detail: "bad access".to_string(),
        }
    }

    #[test]
    fn fail_mode_violation_fails_bundle() {
        let bundle =
            CheckerBundle::from_violations(CheckerMode::Fail, vec![violation("unmapped", 0x3000)]);
        assert!(bundle.failed());
        assert!(!bundle.passed());
        assert_eq!(bundle.status(), "failed");
        assert_eq!(bundle.total(), 1);
        assert_eq!(bundle.document()["mode"], json!("fail"));
        assert_eq!(bundle.document()["checked"], json!(true));
        assert_eq!(
            bundle.document()["violations"][0]["rule"],
            json!("unmapped")
        );
        assert_eq!(bundle.document()["violations"][0]["addr"], json!(0x3000));
        assert_eq!(bundle.document()["violations"][0]["size"], json!(4));
        assert_eq!(bundle.document()["violations"][0]["kind"], json!("read"));
        assert_eq!(bundle.document()["violations"][0]["initiator"], json!(3));
        assert_eq!(bundle.document()["summary"]["total"], json!(1));
        assert_eq!(
            bundle.document()["summary"]["by_rule"],
            json!([{"rule": "unmapped", "count": 1}])
        );
        let mut body = bundle.document().clone();
        let object = body.as_object_mut().unwrap();
        object.remove("digest");
        object.remove("digest_alg");
        assert_eq!(bundle.document()["digest"], json!(canonical_sha256(&body)));
    }

    #[test]
    fn warn_records_but_passes_and_off_records_nothing() {
        let warn = CheckerBundle::from_violations(
            CheckerMode::Warn,
            vec![violation("misaligned", 0x1001)],
        );
        assert!(warn.passed());
        assert_eq!(warn.status(), "passed");
        assert_eq!(warn.total(), 1);
        assert_eq!(warn.document()["mode"], json!("warn"));

        let off =
            CheckerBundle::from_violations(CheckerMode::Off, vec![violation("unmapped", 0x3000)]);
        assert!(off.passed());
        assert_eq!(off.status(), "passed");
        assert_eq!(off.total(), 0);
        assert_eq!(off.document()["checked"], json!(false));
        assert_eq!(off.document()["violations"], json!([]));
        assert_eq!(off.document()["summary"]["total"], json!(0));
    }

    #[test]
    fn cross_model_checker_reports_rules_and_gates_fail_mode() {
        use rhetsim_kit::class::ModelTolerance;
        use rhetsim_kit::conformance::{CanonicalEvent, CrossModelObservation};
        use std::collections::BTreeMap;
        let base = CrossModelObservation {
            model: "functional".to_string(),
            io_contract: true,
            preserves_invariant_metrics: true,
            canonical_events: vec![CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1")],
            invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
            metrics: BTreeMap::from([("jobs".to_string(), 1), ("duration".to_string(), 0)]),
            tolerances: Vec::new(),
        };
        let timed = CrossModelObservation {
            model: "loose".to_string(),
            io_contract: true,
            preserves_invariant_metrics: true,
            canonical_events: vec![
                CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1"),
                CanonicalEvent::dma("dev", "complete job=1"),
            ],
            invariant_metrics: BTreeMap::from([("jobs".to_string(), 2)]),
            metrics: BTreeMap::from([("jobs".to_string(), 2), ("duration".to_string(), 10)]),
            tolerances: vec![ModelTolerance::new("duration", "functional", 0, 0)],
        };
        let observations = vec![base, timed];
        let violations = cross_model_violations(&observations);
        assert_eq!(violations.len(), 3);
        let rules: Vec<&str> = violations.iter().map(|violation| violation.rule).collect();
        assert_eq!(
            rules,
            vec![
                "cross_model_canonical_event",
                "cross_model_invariant_metric",
                "cross_model_tolerance"
            ]
        );

        let warn = CrossModelChecker::new(CheckerMode::Warn);
        warn.check(&observations).expect("warn mode passes");
        let bundle = CheckerBundle::from_violations(CheckerMode::Warn, warn.violations());
        assert!(bundle.passed());
        assert_eq!(bundle.total(), 3);
        assert!(bundle
            .summary()
            .by_rule
            .iter()
            .any(|(rule, count)| rule == "cross_model_canonical_event" && *count == 1));

        let fail = CrossModelChecker::new(CheckerMode::Fail);
        let error = fail.check(&observations).expect_err("fail mode rejects");
        assert!(matches!(error, OmniError::CheckerViolation(_)), "{error}");
        let bundle = CheckerBundle::from_violations(CheckerMode::Fail, fail.violations());
        assert!(bundle.failed());

        let off = CrossModelChecker::new(CheckerMode::Off);
        off.check(&observations).expect("off mode skips");
        assert!(off.violations().is_empty());
    }

    #[test]
    fn cross_model_bundle_records_summary_and_stable_digest() {
        let violations = vec![
            Violation {
                rule: "cross_model_invariant_metric",
                addr: 0,
                size: MemAccessSize::U32,
                kind: MemAccessKind::Read,
                initiator: 0,
                detail: "invariant metric 'jobs' differs: functional=1 loose=2".to_string(),
            },
            violation("unmapped", 0x3000),
        ];
        let summary = CrossModelSummary {
            models: vec!["functional".to_string(), "loose".to_string()],
            rules: vec![
                "cross_model_canonical_event",
                "cross_model_invariant_metric",
                "cross_model_tolerance",
            ],
        };
        let first = CheckerBundle::from_violations_with_cross_model(
            CheckerMode::Warn,
            violations.clone(),
            Some(summary.clone()),
        );
        let document = first.document();
        assert_eq!(
            document["cross_model"]["models"],
            json!(["functional", "loose"])
        );
        assert_eq!(
            document["cross_model"]["rules"].as_array().unwrap().len(),
            3
        );
        assert!(document["cross_model"]["rules"]
            .as_array()
            .unwrap()
            .contains(&json!("cross_model_canonical_event")));
        assert!(document["digest"].is_string());
        // The digest covers the cross_model section: removing it changes the
        // digest, and identical inputs produce identical digests.
        let second = CheckerBundle::from_violations_with_cross_model(
            CheckerMode::Warn,
            violations.clone(),
            Some(summary.clone()),
        );
        assert_eq!(second.document()["digest"], document["digest"]);
        let without = CheckerBundle::from_violations(CheckerMode::Warn, violations.clone());
        assert_ne!(without.document()["digest"], document["digest"]);
        // The cross-model rules show up in the rule summary.
        assert!(first
            .summary()
            .by_rule
            .iter()
            .any(|(rule, count)| rule == "cross_model_invariant_metric" && *count == 1));
    }

    #[test]
    fn cross_model_checker_treats_empty_and_consistent_observations_as_clean() {
        use rhetsim_kit::conformance::{CanonicalEvent, CrossModelObservation};
        use std::collections::BTreeMap;

        // Empty observations: nothing to compare, nothing to report.
        for mode in [CheckerMode::Off, CheckerMode::Warn, CheckerMode::Fail] {
            let checker = CrossModelChecker::new(mode);
            checker.check(&[]).expect("empty observations must pass");
            assert!(checker.violations().is_empty());
        }

        // Identical observations: Fail mode must not reject a clean pair.
        let base = CrossModelObservation {
            model: "functional".to_string(),
            io_contract: true,
            preserves_invariant_metrics: true,
            canonical_events: vec![CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1")],
            invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
            metrics: BTreeMap::from([("jobs".to_string(), 1)]),
            tolerances: Vec::new(),
        };
        let identical = base.clone();
        let fail = CrossModelChecker::new(CheckerMode::Fail);
        fail.check(&[base, identical])
            .expect("consistent observations must pass Fail mode");
        assert!(fail.violations().is_empty());
    }
}
