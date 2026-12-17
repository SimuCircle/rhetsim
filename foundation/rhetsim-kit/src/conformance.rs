//! Pure Component Kit conformance report and class checks.
//!
//! These types and checks depend only on the component model: report
//! serialization, metadata/model declaration validation and typed config
//! validation. Realization-based checks (MMIO/IRQ/DMA, fidelity resolution,
//! multi-instance behavior) live in the conformance harness in the simulator
//! layer because they require the Realizer.

use crate::class::{
    ComponentClass, ConfidenceLevel, EvidenceKind, ModelDesc, ModelEvidence, ModelTolerance,
};
use crate::rhetsim_core::backend::timing::FidelityLevel;
use serde_json::Value;
use std::collections::BTreeMap;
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

/// Check the evidence metadata attached to one model declaration.
///
/// Admission rules (also documented in `docs/architecture/ip-model.md`):
///
/// - A `Functional` model must not claim latency/deferred completion and may
///   leave its evidence `Unverified`.
/// - Every non-functional model or timing/latency claim requires evidence of
///   at least `Analytical` strength with a non-empty method, a reference and
///   an explicit confidence level.
/// - `Analytical` evidence may only use low confidence and must not claim a
///   measured error bound.
/// - `Calibrated` evidence requires medium confidence, a reference and an
///   error bound; `RtlCosim`/`Silicon` require confidence and an error bound
///   (high confidence is reserved for RTL co-simulation or silicon).
/// - `CycleAccurate` requires `RtlCosim` or `Silicon` evidence with medium or
///   high confidence and an error bound.
pub fn check_model_evidence(model: &ModelDesc) -> Result<(), String> {
    let evidence: &ModelEvidence = &model.evidence;
    let method = evidence.method.trim();
    let reference = evidence
        .reference
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let non_functional = model.fidelity != FidelityLevel::Functional;

    if !non_functional && model.guarantees.claims_timing() {
        return Err(format!(
            "functional model must not claim latency/deferred completion (guarantees: latency_modeled={}, deferred_completion={})",
            model.guarantees.latency_modeled, model.guarantees.deferred_completion
        ));
    }
    let timing_claim = non_functional || model.guarantees.claims_timing();

    match evidence.kind {
        EvidenceKind::Unverified => {
            if !method.is_empty()
                || reference.is_some()
                || evidence.confidence.is_some()
                || evidence.error_bound_pct.is_some()
            {
                return Err(
                    "unverified evidence must not declare method/reference/confidence/error_bound_pct"
                        .to_string(),
                );
            }
            if timing_claim {
                return Err(format!(
                    "fidelity '{}' with timing guarantees requires analytical or stronger evidence (found unverified)",
                    model.fidelity.name()
                ));
            }
            return Ok(());
        }
        EvidenceKind::Analytical => {
            if method.is_empty() {
                return Err("analytical evidence requires a non-empty method".to_string());
            }
            if let Some(confidence) = evidence.confidence {
                if confidence != ConfidenceLevel::Low {
                    return Err(format!(
                        "analytical evidence cannot claim {} confidence (only low or unset is allowed)",
                        confidence.name()
                    ));
                }
            }
            if evidence.error_bound_pct.is_some() {
                return Err(
                    "analytical evidence must not declare an error_bound_pct; use calibrated/rtl_cosim/silicon for measured bounds"
                        .to_string(),
                );
            }
        }
        EvidenceKind::Calibrated => {
            if method.is_empty() {
                return Err("calibrated evidence requires a non-empty method".to_string());
            }
            match evidence.confidence {
                Some(ConfidenceLevel::Medium) => {}
                Some(other) => {
                    return Err(format!(
                        "calibrated evidence requires medium confidence (found {})",
                        other.name()
                    ));
                }
                None => {
                    return Err(
                        "calibrated evidence requires an explicit confidence level".to_string()
                    );
                }
            }
            if evidence.error_bound_pct.is_none() {
                return Err("calibrated evidence requires error_bound_pct".to_string());
            }
            if reference.is_none() {
                return Err("calibrated evidence requires a reference".to_string());
            }
        }
        EvidenceKind::RtlCosim | EvidenceKind::Silicon => {
            if method.is_empty() {
                return Err(format!(
                    "{} evidence requires a non-empty method",
                    evidence.kind.name()
                ));
            }
            if evidence.confidence.is_none() {
                return Err(format!(
                    "{} evidence requires an explicit confidence level",
                    evidence.kind.name()
                ));
            }
            if !matches!(
                evidence.confidence,
                Some(ConfidenceLevel::Medium | ConfidenceLevel::High)
            ) {
                return Err(format!(
                    "{} evidence requires medium or high confidence",
                    evidence.kind.name()
                ));
            }
            if evidence.error_bound_pct.is_none() {
                return Err(format!(
                    "{} evidence requires error_bound_pct",
                    evidence.kind.name()
                ));
            }
            if reference.is_none() {
                return Err(format!(
                    "{} evidence requires a reference",
                    evidence.kind.name()
                ));
            }
        }
    }

    if timing_claim {
        if method.is_empty() {
            return Err("timing/latency model requires a non-empty evidence method".to_string());
        }
        if reference.is_none() {
            return Err(
                "timing/latency model requires an evidence reference (methodology, source or data)"
                    .to_string(),
            );
        }
        if evidence.confidence.is_none() {
            return Err("timing/latency model requires an explicit confidence level".to_string());
        }
    }

    if model.fidelity == FidelityLevel::CycleAccurate {
        if !matches!(
            evidence.kind,
            EvidenceKind::RtlCosim | EvidenceKind::Silicon
        ) {
            return Err(format!(
                "cycle_accurate fidelity requires rtl_cosim or silicon evidence (found {})",
                evidence.kind.name()
            ));
        }
        if !matches!(
            evidence.confidence,
            Some(ConfidenceLevel::Medium | ConfidenceLevel::High)
        ) {
            return Err("cycle_accurate fidelity requires medium or high confidence".to_string());
        }
        if evidence.error_bound_pct.is_none() {
            return Err("cycle_accurate fidelity requires error_bound_pct".to_string());
        }
    }

    Ok(())
}

pub fn check_models(class: &ComponentClass) -> Result<(), String> {
    if class.models.is_empty() {
        if let Some(level) = class
            .fidelities
            .iter()
            .find(|level| **level != FidelityLevel::Functional)
        {
            return Err(format!(
                "models are empty but declared fidelity '{}' requires a model declaration with evidence",
                level.name()
            ));
        }
    }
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
        check_model_evidence(model).map_err(|error| format!("model '{}': {error}", model.name))?;
        for tolerance in &model.tolerances {
            check_model_tolerance(class, model, tolerance)
                .map_err(|error| format!("model '{}': {error}", model.name))?;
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

fn declared_metric<'a>(
    model: &'a ModelDesc,
    name: &str,
) -> Option<&'a crate::rhetsim_core::metrics::MetricDesc> {
    model.metrics.iter().find(|desc| desc.name == name)
}

fn check_model_tolerance(
    class: &ComponentClass,
    model: &ModelDesc,
    tolerance: &ModelTolerance,
) -> Result<(), String> {
    let metric_name = tolerance.metric.trim();
    if metric_name.is_empty() {
        return Err("tolerance metric is empty".to_string());
    }
    let reference_name = tolerance.reference.trim();
    if reference_name.is_empty() {
        return Err(format!(
            "tolerance for metric '{metric_name}' has an empty reference model"
        ));
    }
    if reference_name == model.name {
        return Err(format!(
            "tolerance for metric '{metric_name}' references itself ('{reference_name}')"
        ));
    }
    let Some(model_metric) = declared_metric(model, metric_name) else {
        return Err(format!(
            "tolerance metric '{metric_name}' is not declared by model '{}'",
            model.name
        ));
    };
    if model_metric.invariant {
        return Err(format!(
            "tolerance metric '{metric_name}' is invariant; invariant metrics are compared exactly"
        ));
    }
    let Some(reference) = class
        .models
        .iter()
        .find(|candidate| candidate.name == reference_name)
    else {
        return Err(format!(
            "tolerance for metric '{metric_name}' references unknown model '{reference_name}'"
        ));
    };
    let Some(reference_metric) = declared_metric(reference, metric_name) else {
        return Err(format!(
            "reference model '{reference_name}' does not declare tolerance metric '{metric_name}'"
        ));
    };
    if reference_metric.invariant {
        return Err(format!(
            "reference model '{reference_name}' declares tolerance metric '{metric_name}' as invariant"
        ));
    }
    if model_metric.unit != reference_metric.unit || model_metric.kind != reference_metric.kind {
        return Err(format!(
            "tolerance metric '{metric_name}' has a different definition on '{}' and '{reference_name}'",
            model.name
        ));
    }
    Ok(())
}

/// One normalized external event used for functional/performance cross-model
/// comparison (MMIO access, effective IRQ transition or DMA completion).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CanonicalEvent {
    /// Event category.
    pub kind: CanonicalEventKind,
    /// Unit/component target that produced the event.
    pub target: String,
    /// Normalized payload (address/value/irq/completion detail).
    pub detail: String,
}

/// Canonical event category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalEventKind {
    /// MMIO read or write.
    Mmio,
    /// Effective IRQ level transition.
    Irq,
    /// DMA/completion event.
    Dma,
}

impl CanonicalEventKind {
    /// Stable category name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mmio => "mmio",
            Self::Irq => "irq",
            Self::Dma => "dma",
        }
    }
}

impl CanonicalEvent {
    /// Create an MMIO canonical event.
    pub fn mmio(target: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            kind: CanonicalEventKind::Mmio,
            target: target.into(),
            detail: detail.into(),
        }
    }

    /// Create an IRQ canonical event.
    pub fn irq(target: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            kind: CanonicalEventKind::Irq,
            target: target.into(),
            detail: detail.into(),
        }
    }

    /// Create a DMA completion canonical event.
    pub fn dma(target: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            kind: CanonicalEventKind::Dma,
            target: target.into(),
            detail: detail.into(),
        }
    }

    /// Stable line representation used in diffs and reports.
    pub fn line(&self) -> String {
        format!("{}|{}|{}", self.kind.name(), self.target, self.detail)
    }
}

/// Comparison rule that produced a cross-model finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossModelRule {
    /// Canonical MMIO/IRQ/DMA event sequence mismatch.
    CanonicalEvent,
    /// Invariant metric mismatch.
    InvariantMetric,
    /// Non-invariant metric outside its declared tolerance envelope.
    MetricTolerance,
}

impl CrossModelRule {
    /// Stable checker rule name.
    pub fn name(self) -> &'static str {
        match self {
            Self::CanonicalEvent => "cross_model_canonical_event",
            Self::InvariantMetric => "cross_model_invariant_metric",
            Self::MetricTolerance => "cross_model_tolerance",
        }
    }
}

/// One cross-model validation failure.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CrossModelFinding {
    /// Rule that failed.
    pub rule: CrossModelRule,
    /// Human-readable detail including model names and values.
    pub detail: String,
}

/// Observable model result fed into cross-model validation.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CrossModelObservation {
    /// Model name.
    pub model: String,
    /// Whether the model preserves the external IO contract.
    pub io_contract: bool,
    /// Whether the model preserves invariant metrics.
    pub preserves_invariant_metrics: bool,
    /// Canonical MMIO/IRQ/DMA event sequence.
    pub canonical_events: Vec<CanonicalEvent>,
    /// Invariant metric values by contract name.
    pub invariant_metrics: BTreeMap<String, u64>,
    /// All sampled metric values by contract name.
    pub metrics: BTreeMap<String, u64>,
    /// Declarative deviation envelopes.
    pub tolerances: Vec<ModelTolerance>,
}

/// Compare two canonical event sequences exactly, reporting the first
/// divergence.
pub fn compare_canonical_events(
    expected: &[CanonicalEvent],
    actual: &[CanonicalEvent],
) -> Result<(), String> {
    let common = expected.len().min(actual.len());
    for index in 0..common {
        if expected[index] != actual[index] {
            return Err(format!(
                "first divergence at canonical event #{index}: expected {} actual {}",
                expected[index].line(),
                actual[index].line()
            ));
        }
    }
    if expected.len() != actual.len() {
        return Err(format!(
            "canonical event count mismatch: expected {}, actual {} (first extra: {})",
            expected.len(),
            actual.len(),
            if actual.len() > common {
                actual[common].line()
            } else {
                expected[common].line()
            }
        ));
    }
    Ok(())
}

/// Whether `actual` lies inside `tolerance`'s envelope around `reference`.
///
/// `allowed = absolute + ceil(reference * relative_pct / 100)`.
pub fn tolerance_allows(reference: u64, actual: u64, tolerance: &ModelTolerance) -> bool {
    let diff = u128::from(actual.abs_diff(reference));
    let relative = (u128::from(reference) * u128::from(tolerance.relative_pct)).div_ceil(100);
    diff <= u128::from(tolerance.absolute) + relative
}

/// Validate a set of model observations according to the A2 contract:
///
/// - models claiming `io_contract` must match the first `io_contract` model's
///   canonical MMIO/IRQ/DMA event sequence exactly;
/// - models claiming `preserves_invariant_metrics` must match the first such
///   model's invariant metrics exactly;
/// - declared tolerances bound non-invariant metrics against their named
///   reference model using [`tolerance_allows`].
pub fn compare_cross_model_observations(
    observations: &[CrossModelObservation],
) -> Vec<CrossModelFinding> {
    let mut findings = Vec::new();
    if let Some(baseline_index) = observations.iter().position(|obs| obs.io_contract) {
        let baseline = &observations[baseline_index];
        for (index, obs) in observations.iter().enumerate() {
            if index == baseline_index || !obs.io_contract {
                continue;
            }
            if let Err(error) =
                compare_canonical_events(&baseline.canonical_events, &obs.canonical_events)
            {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::CanonicalEvent,
                    detail: format!("{} vs {}: {error}", baseline.model, obs.model),
                });
            }
        }
    }
    if let Some(baseline_index) = observations
        .iter()
        .position(|obs| obs.preserves_invariant_metrics)
    {
        let baseline = &observations[baseline_index];
        for (index, obs) in observations.iter().enumerate() {
            if index == baseline_index || !obs.preserves_invariant_metrics {
                continue;
            }
            for (name, value) in &baseline.invariant_metrics {
                match obs.invariant_metrics.get(name) {
                    Some(observed) if observed == value => {}
                    Some(observed) => findings.push(CrossModelFinding {
                        rule: CrossModelRule::InvariantMetric,
                        detail: format!(
                            "invariant metric '{name}' differs: {}={value} {}={observed}",
                            baseline.model, obs.model
                        ),
                    }),
                    None => findings.push(CrossModelFinding {
                        rule: CrossModelRule::InvariantMetric,
                        detail: format!(
                            "{}: invariant metric '{name}' is missing (present at {})",
                            obs.model, baseline.model
                        ),
                    }),
                }
            }
        }
    }
    for obs in observations {
        for tolerance in &obs.tolerances {
            let Some(reference) = observations
                .iter()
                .find(|candidate| candidate.model == tolerance.reference)
            else {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{}: tolerance metric '{}' references unknown model '{}'",
                        obs.model, tolerance.metric, tolerance.reference
                    ),
                });
                continue;
            };
            let Some(actual) = obs.metrics.get(&tolerance.metric).copied() else {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{}: tolerance metric '{}' is missing",
                        obs.model, tolerance.metric
                    ),
                });
                continue;
            };
            let Some(reference_value) = reference.metrics.get(&tolerance.metric).copied() else {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{}: reference model has no metric '{}'",
                        reference.model, tolerance.metric
                    ),
                });
                continue;
            };
            if !tolerance_allows(reference_value, actual, tolerance) {
                let diff = actual.abs_diff(reference_value);
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{}: metric '{}'={} vs {}={} deviates by {} (allowed relative {}%, absolute {})",
                        obs.model,
                        tolerance.metric,
                        actual,
                        reference.model,
                        reference_value,
                        diff,
                        tolerance.relative_pct,
                        tolerance.absolute
                    ),
                });
            }
        }
    }
    findings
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::{ComponentCategory, ComponentClass, ModelGuarantees};
    use crate::rhetsim_core::metrics::{MetricDesc, MetricKind, MetricUnit};

    const METRIC: &[MetricDesc] = &[MetricDesc {
        name: "jobs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "test job count",
    }];

    fn class_with(models: Vec<ModelDesc>, fidelities: &[FidelityLevel]) -> ComponentClass {
        let mut class = ComponentClass::builder("test-evidence", ComponentCategory::Misc)
            .version("1.0.0")
            .unit_factory(|_ctx| {
                Err(crate::rhetsim_core::error::OmniError::NotSupported(
                    "test class",
                ))
            })
            .build()
            .expect("class");
        // `ComponentClassBuilder::build` now rejects invalid declarations
        // upstream, so overwrite the public fields to exercise check_models
        // directly on otherwise-unbuildable classes.
        class.models = models;
        class.fidelities = fidelities.to_vec();
        class
    }

    fn timed_model(level: FidelityLevel, evidence: ModelEvidence) -> ModelDesc {
        ModelDesc::new("timed", level)
            .guarantees(ModelGuarantees::ACCOUNTING)
            .metrics(METRIC)
            .evidence(evidence)
    }

    fn analytical() -> ModelEvidence {
        ModelEvidence::analytical("resource accounting from architectural assumptions")
            .reference("docs/design/evidence.md")
            .confidence(ConfidenceLevel::Low, None)
    }

    #[test]
    fn functional_model_can_be_unverified() {
        let class = class_with(
            vec![ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC)],
            &[FidelityLevel::Functional],
        );
        assert!(check_models(&class).is_ok());
    }

    #[test]
    fn empty_models_allowed_for_functional_only_class() {
        let class = class_with(Vec::new(), &[FidelityLevel::Functional]);
        assert!(check_models(&class).is_ok());
    }

    #[test]
    fn empty_models_rejected_for_non_functional_class() {
        let error = check_models(&class_with(
            Vec::new(),
            &[FidelityLevel::Functional, FidelityLevel::Loose],
        ))
        .expect_err("non-functional empty models must fail");
        assert!(
            error.contains("requires a model declaration with evidence"),
            "{error}"
        );
    }

    #[test]
    fn functional_model_must_not_claim_timing() {
        let model = ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::ACCOUNTING)
            .metrics(METRIC);
        let class = class_with(vec![model], &[FidelityLevel::Functional]);
        let error = check_models(&class).expect_err("timed functional model must fail");
        assert!(
            error.contains("must not claim latency/deferred completion"),
            "{error}"
        );
    }

    #[test]
    fn non_functional_requires_evidence() {
        let model = timed_model(FidelityLevel::Loose, ModelEvidence::unverified());
        let class = class_with(
            vec![
                ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
                model,
            ],
            &[FidelityLevel::Functional, FidelityLevel::Loose],
        );
        let error = check_models(&class).expect_err("unverified timing model must fail");
        assert!(
            error.contains("requires analytical or stronger evidence"),
            "{error}"
        );
    }

    #[test]
    fn analytical_evidence_accepts_explicit_low_confidence() {
        let class = class_with(
            vec![
                ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
                timed_model(FidelityLevel::Approximate, analytical()),
            ],
            &[FidelityLevel::Functional, FidelityLevel::Approximate],
        );
        assert!(check_models(&class).is_ok());
    }

    #[test]
    fn analytical_evidence_rejects_medium_or_high_and_error_bounds() {
        let medium = ModelEvidence::analytical("assumption")
            .reference("doc")
            .confidence(ConfidenceLevel::Medium, None);
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, medium))
            .expect_err("analytical medium must fail");
        assert!(error.contains("cannot claim medium confidence"), "{error}");

        let with_bound = ModelEvidence::analytical("assumption")
            .reference("doc")
            .confidence(ConfidenceLevel::Low, Some(5));
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, with_bound))
            .expect_err("analytical error bound must fail");
        assert!(
            error.contains("must not declare an error_bound_pct"),
            "{error}"
        );
    }

    #[test]
    fn timing_claim_requires_method_reference_and_confidence() {
        let no_reference =
            ModelEvidence::analytical("assumption").confidence(ConfidenceLevel::Low, None);
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, no_reference))
            .expect_err("timing model without reference must fail");
        assert!(error.contains("requires an evidence reference"), "{error}");

        let no_confidence = ModelEvidence::analytical("assumption").reference("doc");
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, no_confidence))
            .expect_err("timing model without confidence must fail");
        assert!(error.contains("explicit confidence level"), "{error}");

        let empty_method = ModelEvidence::analytical("  ")
            .reference("doc")
            .confidence(ConfidenceLevel::Low, None);
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, empty_method))
            .expect_err("empty method must fail");
        assert!(error.contains("non-empty method"), "{error}");
    }

    #[test]
    fn calibrated_evidence_requires_medium_confidence_and_bound() {
        let ok = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
            .confidence(ConfidenceLevel::Medium, Some(7));
        assert!(check_model_evidence(&timed_model(FidelityLevel::Loose, ok)).is_ok());

        let low = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
            .confidence(ConfidenceLevel::Low, Some(7));
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, low))
            .expect_err("calibrated low must fail");
        assert!(error.contains("requires medium confidence"), "{error}");

        let no_bound = ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
            .confidence(ConfidenceLevel::Medium, None);
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, no_bound))
            .expect_err("calibrated without error bound must fail");
        assert!(error.contains("requires error_bound_pct"), "{error}");
    }

    #[test]
    fn high_confidence_reserved_for_rtl_or_silicon() {
        let high_calibrated =
            ModelEvidence::calibrated("benchmark regression", "bench/results.csv")
                .confidence(ConfidenceLevel::High, Some(2));
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, high_calibrated))
            .expect_err("calibrated high must fail");
        assert!(error.contains("requires medium confidence"), "{error}");
    }

    #[test]
    fn cycle_accurate_requires_rtl_or_silicon_evidence() {
        let analytical_cycle = timed_model(FidelityLevel::CycleAccurate, analytical());
        let error = check_model_evidence(&analytical_cycle)
            .expect_err("analytical cycle_accurate must fail");
        assert!(
            error.contains("requires rtl_cosim or silicon evidence"),
            "{error}"
        );

        let rtl = ModelEvidence::rtl_cosim("lockstep co-simulation", "rtl/accel-commit")
            .confidence(ConfidenceLevel::High, Some(1));
        let ok = timed_model(FidelityLevel::CycleAccurate, rtl);
        assert!(check_model_evidence(&ok).is_ok());

        let rtl_low = ModelEvidence::rtl_cosim("lockstep co-simulation", "rtl/accel-commit")
            .confidence(ConfidenceLevel::Low, Some(1));
        let error =
            check_model_evidence(&timed_model(FidelityLevel::CycleAccurate, rtl_low.clone()))
                .expect_err("low confidence cycle_accurate must fail");
        assert!(
            error.contains("requires medium or high confidence"),
            "{error}"
        );
        let error = check_model_evidence(&timed_model(FidelityLevel::Loose, rtl_low))
            .expect_err("low confidence rtl_cosim must fail");
        assert!(
            error.contains("rtl_cosim evidence requires medium or high confidence"),
            "{error}"
        );
    }

    #[test]
    fn unverified_evidence_rejects_metadata() {
        let mut evidence = ModelEvidence::unverified();
        evidence.method = "looks calibrated".to_string();
        let model = ModelDesc::new("functional", FidelityLevel::Functional).evidence(evidence);
        let error = check_model_evidence(&model).expect_err("unverified metadata must fail");
        assert!(
            error.contains("unverified evidence must not declare"),
            "{error}"
        );
    }

    #[test]
    fn class_models_cover_declared_fidelities_and_evidence() {
        let bad = class_with(
            vec![
                ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
                timed_model(
                    FidelityLevel::Loose,
                    ModelEvidence::analytical("assumption"),
                ),
            ],
            &[FidelityLevel::Functional, FidelityLevel::Loose],
        );
        let error = check_models(&bad).expect_err("missing reference/confidence must fail");
        assert!(error.contains("model 'timed'"), "{error}");

        let good = class_with(
            vec![
                ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
                timed_model(FidelityLevel::Loose, analytical()),
            ],
            &[FidelityLevel::Functional, FidelityLevel::Loose],
        );
        assert!(check_models(&good).is_ok());
    }

    #[test]
    fn tolerance_rejects_missing_non_invariant_metric_and_self_reference() {
        let timed_a = timed_model(FidelityLevel::Loose, analytical());
        let mut timed_b = timed_model(FidelityLevel::Approximate, analytical());
        timed_b.name = "approx".to_string();
        timed_b.tolerances = vec![ModelTolerance::new("jobs", "timed", 10, 0)];
        let class = class_with(
            vec![
                ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
                timed_a.clone(),
                timed_b,
            ],
            &[
                FidelityLevel::Functional,
                FidelityLevel::Loose,
                FidelityLevel::Approximate,
            ],
        );
        let error = check_models(&class).expect_err("invariant tolerance must fail");
        assert!(error.contains("is invariant"), "{error}");

        let mut bad = timed_a;
        bad.tolerances = vec![ModelTolerance::new("jobs", "timed", 10, 0)];
        let class = class_with(
            vec![
                ModelDesc::new("functional", FidelityLevel::Functional).metrics(METRIC),
                bad,
            ],
            &[FidelityLevel::Functional, FidelityLevel::Loose],
        );
        let error = check_models(&class).expect_err("self tolerance must fail");
        assert!(error.contains("references itself"), "{error}");
    }

    #[test]
    fn tolerance_validation_accepts_non_invariant_metric_reference() {
        const DURATION: &[MetricDesc] = &[MetricDesc {
            name: "duration_ns",
            unit: MetricUnit::Nanoseconds,
            kind: MetricKind::Gauge,
            invariant: false,
            description: "duration",
        }];
        let reference = timed_model(FidelityLevel::Loose, analytical())
            .metrics(DURATION)
            .tolerance(ModelTolerance::new("duration_ns", "functional", 0, 0));
        let mut reference = reference;
        reference.name = "loose".to_string();
        let functional = ModelDesc::new("functional", FidelityLevel::Functional).metrics(DURATION);
        let mut candidate = timed_model(FidelityLevel::Approximate, analytical())
            .metrics(DURATION)
            .tolerance(ModelTolerance::new("duration_ns", "loose", 100, 0));
        candidate.name = "approx".to_string();
        let class = class_with(
            vec![functional, reference, candidate],
            &[
                FidelityLevel::Functional,
                FidelityLevel::Loose,
                FidelityLevel::Approximate,
            ],
        );
        assert!(check_models(&class).is_ok());

        let mut bad_ref = timed_model(FidelityLevel::Approximate, analytical())
            .metrics(DURATION)
            .tolerance(ModelTolerance::new("duration_ns", "missing", 100, 0));
        bad_ref.name = "approx".to_string();
        let functional = ModelDesc::new("functional", FidelityLevel::Functional).metrics(DURATION);
        let mut loose = timed_model(FidelityLevel::Loose, analytical()).metrics(DURATION);
        loose.name = "loose".to_string();
        let class = class_with(
            vec![functional, loose, bad_ref],
            &[
                FidelityLevel::Functional,
                FidelityLevel::Loose,
                FidelityLevel::Approximate,
            ],
        );
        let error = check_models(&class).expect_err("unknown reference must fail");
        assert!(error.contains("unknown model 'missing'"), "{error}");
    }

    #[test]
    fn canonical_event_comparison_reports_first_divergence_and_length() {
        let expected = vec![
            CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1"),
            CanonicalEvent::irq("irq1", "raise"),
            CanonicalEvent::dma("dev", "complete job=1"),
        ];
        let actual = vec![
            CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1"),
            CanonicalEvent::irq("irq1", "raise"),
            CanonicalEvent::dma("dev", "complete job=2"),
        ];
        let error = compare_canonical_events(&expected, &actual).expect_err("mismatch");
        assert!(error.contains("canonical event #2"), "{error}");
        assert!(error.contains("complete job=1"), "{error}");

        let short = vec![expected[0].clone()];
        let error = compare_canonical_events(&expected, &short).expect_err("length mismatch");
        assert!(error.contains("count mismatch"), "{error}");
        assert!(error.contains("first extra: irq|irq1|raise"), "{error}");
    }

    #[test]
    fn tolerance_envelope_uses_absolute_plus_relative_bound() {
        let exact_equal = ModelTolerance::new("duration_ns", "loose", 0, 0);
        assert!(tolerance_allows(100, 100, &exact_equal));
        assert!(!tolerance_allows(100, 101, &exact_equal));

        let relative_only = ModelTolerance::new("duration_ns", "loose", 100, 0);
        assert!(tolerance_allows(100, 200, &relative_only));
        assert!(!tolerance_allows(100, 201, &relative_only));

        let mixed = ModelTolerance::new("duration_ns", "loose", 10, 3);
        assert!(tolerance_allows(100, 113, &mixed));
        assert!(!tolerance_allows(100, 114, &mixed));
        // ceil(101 * 10 / 100) = 11, + 3 = 14
        assert!(tolerance_allows(101, 115, &mixed));
        assert!(!tolerance_allows(101, 116, &mixed));
    }

    #[test]
    fn cross_model_observations_consume_guarantees_and_tolerances() {
        use std::collections::BTreeMap;
        let event = CanonicalEvent::mmio("dev0", "write offset=0x0 value=0x1");
        let base = CrossModelObservation {
            model: "functional".to_string(),
            io_contract: true,
            preserves_invariant_metrics: true,
            canonical_events: vec![event.clone()],
            invariant_metrics: BTreeMap::from([("jobs".to_string(), 1)]),
            metrics: BTreeMap::from([("jobs".to_string(), 1), ("duration".to_string(), 0)]),
            tolerances: Vec::new(),
        };
        let mut timed = CrossModelObservation {
            model: "loose".to_string(),
            io_contract: true,
            preserves_invariant_metrics: true,
            canonical_events: vec![event.clone(), CanonicalEvent::dma("dev", "complete job=1")],
            invariant_metrics: BTreeMap::from([("jobs".to_string(), 2)]),
            metrics: BTreeMap::from([("jobs".to_string(), 2), ("duration".to_string(), 100)]),
            tolerances: vec![ModelTolerance::new("duration", "functional", 100, 0)],
        };
        let findings = compare_cross_model_observations(&[base.clone(), timed.clone()]);
        assert!(findings
            .iter()
            .any(|f| f.rule == CrossModelRule::CanonicalEvent));
        assert!(findings
            .iter()
            .any(|f| f.rule == CrossModelRule::InvariantMetric));
        assert!(findings
            .iter()
            .any(|f| f.rule == CrossModelRule::MetricTolerance));

        timed.io_contract = false;
        timed.preserves_invariant_metrics = false;
        timed.tolerances = vec![ModelTolerance::new("duration", "loose", 100, 0)];
        let mut timed2 = timed.clone();
        timed2.metrics.insert("duration".to_string(), 150);
        let findings = compare_cross_model_observations(&[base.clone(), timed, timed2]);
        assert!(findings.is_empty(), "{findings:?}");

        let mut timed = base.clone();
        timed.model = "loose".to_string();
        timed.metrics.insert("duration".to_string(), 100);
        let mut approx = base;
        approx.model = "approx".to_string();
        approx.io_contract = false;
        approx.preserves_invariant_metrics = false;
        approx.metrics.insert("duration".to_string(), 201);
        approx.tolerances = vec![ModelTolerance::new("duration", "loose", 100, 0)];
        let findings = compare_cross_model_observations(&[timed, approx]);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, CrossModelRule::MetricTolerance);
        assert!(
            findings[0].detail.contains("deviates by 101"),
            "{findings:?}"
        );
    }
}
