//! Pure Component Kit conformance report and class checks.
//!
//! These types and checks depend only on the component model: report
//! serialization, metadata/model declaration validation and typed config
//! validation. Realization-based checks (MMIO/IRQ/DMA, fidelity resolution,
//! multi-instance behavior) live in the conformance harness in the simulator
//! layer because they require the Realizer.

use crate::class::{
    ComponentClass, ComponentRole, ConfidenceLevel, EvidenceKind, ModelDesc, ModelEvidence,
    ModelTolerance,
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
    check_behavior(class)?;
    Ok(())
}

/// Check declarative behavior metadata for consistency with roles and
/// supported system-description formats.
pub fn check_behavior(class: &ComponentClass) -> Result<(), String> {
    if let Some(description) = &class.behavior.system_description {
        if description.formats.is_empty() {
            return Err("system_description behavior declares no formats".to_string());
        }
        for (index, format) in description.formats.iter().enumerate() {
            if description.formats[..index].contains(format) {
                return Err(format!(
                    "system_description behavior duplicates format '{}'",
                    format.name()
                ));
            }
        }
        if !class.roles.contains(&ComponentRole::SystemDescriber) {
            return Err(
                "system_description behavior requires the system_describer role".to_string(),
            );
        }
    }
    if let Some(boot) = &class.behavior.boot {
        if let Some(requirement) = &boot.description {
            if !(class.roles.contains(&ComponentRole::Executable)
                && class.roles.contains(&ComponentRole::BootProtocol))
            {
                return Err(
                    "boot system description requires executable and boot_protocol roles"
                        .to_string(),
                );
            }
            let declared = class
                .behavior
                .system_description
                .as_ref()
                .is_some_and(|description| description.formats.contains(&requirement.format));
            if !declared {
                return Err(format!(
                    "boot requires system description format '{}' but the class does not declare it",
                    requirement.format.name()
                ));
            }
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
    /// Qualified unit identity. Empty for single-component conformance.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    /// Model name (unique within one unit's observations).
    pub model: String,
    /// Whether the model preserves the external IO contract.
    pub io_contract: bool,
    /// Whether the model preserves invariant metrics.
    pub preserves_invariant_metrics: bool,
    /// Whether canonical events were recorded under a deterministic execution
    /// scope and may be compared across passes.
    #[serde(default)]
    pub canonical_events_comparable: bool,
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

fn observation_groups(
    observations: &[CrossModelObservation],
) -> Vec<(&str, Vec<&CrossModelObservation>)> {
    let mut groups: Vec<(&str, Vec<&CrossModelObservation>)> = Vec::new();
    for observation in observations {
        let key = observation.unit.as_str();
        if let Some((_, group)) = groups.iter_mut().find(|(unit, _)| *unit == key) {
            group.push(observation);
        } else {
            groups.push((key, vec![observation]));
        }
    }
    groups
}

fn compare_observation_group(
    unit: &str,
    observations: &[&CrossModelObservation],
    findings: &mut Vec<CrossModelFinding>,
) {
    let prefix = if unit.is_empty() {
        String::new()
    } else {
        format!("unit '{unit}': ")
    };
    // Canonical events are only comparable when every pass for this unit ran
    // under a deterministic execution scope.
    if observations
        .iter()
        .all(|observation| observation.canonical_events_comparable)
    {
        if let Some(baseline_index) = observations
            .iter()
            .position(|observation| observation.io_contract)
        {
            let baseline = observations[baseline_index];
            for (index, observation) in observations.iter().enumerate() {
                if index == baseline_index || !observation.io_contract {
                    continue;
                }
                if let Err(error) = compare_canonical_events(
                    &baseline.canonical_events,
                    &observation.canonical_events,
                ) {
                    findings.push(CrossModelFinding {
                        rule: CrossModelRule::CanonicalEvent,
                        detail: format!(
                            "{prefix}{} vs {}: {error}",
                            baseline.model, observation.model
                        ),
                    });
                }
            }
        }
    }
    if let Some(baseline_index) = observations
        .iter()
        .position(|observation| observation.preserves_invariant_metrics)
    {
        let baseline = observations[baseline_index];
        for (index, observation) in observations.iter().enumerate() {
            if index == baseline_index || !observation.preserves_invariant_metrics {
                continue;
            }
            for (name, value) in &baseline.invariant_metrics {
                match observation.invariant_metrics.get(name) {
                    Some(observed) if observed == value => {}
                    Some(observed) => findings.push(CrossModelFinding {
                        rule: CrossModelRule::InvariantMetric,
                        detail: format!(
                            "{prefix}invariant metric '{name}' differs: {}={value} {}={observed}",
                            baseline.model, observation.model
                        ),
                    }),
                    None => findings.push(CrossModelFinding {
                        rule: CrossModelRule::InvariantMetric,
                        detail: format!(
                            "{prefix}{}: invariant metric '{name}' is missing (present at {})",
                            observation.model, baseline.model
                        ),
                    }),
                }
            }
        }
    }
    for observation in observations {
        for tolerance in &observation.tolerances {
            let Some(reference) = observations
                .iter()
                .find(|candidate| candidate.model == tolerance.reference)
            else {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{prefix}{}: tolerance metric '{}' references unknown model '{}'",
                        observation.model, tolerance.metric, tolerance.reference
                    ),
                });
                continue;
            };
            let Some(actual) = observation.metrics.get(&tolerance.metric).copied() else {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{prefix}{}: tolerance metric '{}' is missing",
                        observation.model, tolerance.metric
                    ),
                });
                continue;
            };
            let Some(reference_value) = reference.metrics.get(&tolerance.metric).copied() else {
                findings.push(CrossModelFinding {
                    rule: CrossModelRule::MetricTolerance,
                    detail: format!(
                        "{prefix}{}: reference model has no metric '{}'",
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
                        "{prefix}{}: metric '{}'={} vs {}={} deviates by {} (allowed relative {}%, absolute {})",
                        observation.model,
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
}

/// Validate a set of model observations according to the A2 contract:
///
/// Observations are grouped by `unit`; rules are applied within each unit so
/// identical metric names or model names across units never collide.
///
/// - models claiming `io_contract` must match the first `io_contract` model's
///   canonical MMIO/IRQ/DMA event sequence exactly, when every observation in
///   the unit group is canonical-comparable (deterministic execution);
/// - models claiming `preserves_invariant_metrics` must match the first such
///   model's invariant metrics exactly;
/// - declared tolerances bound non-invariant metrics against their named
///   reference model in the same unit using [`tolerance_allows`].
pub fn compare_cross_model_observations(
    observations: &[CrossModelObservation],
) -> Vec<CrossModelFinding> {
    let mut findings = Vec::new();
    for (unit, group) in observation_groups(observations) {
        compare_observation_group(unit, &group, &mut findings);
    }
    findings
}

/// Rules actually applicable to `observations`, in stable order.
pub fn cross_model_applied_rules(observations: &[CrossModelObservation]) -> Vec<CrossModelRule> {
    let groups = observation_groups(observations);
    let mut rules = Vec::new();
    let canonical = groups.iter().any(|(_, group)| {
        group.len() > 1
            && group
                .iter()
                .all(|observation| observation.canonical_events_comparable)
            && group.iter().any(|observation| observation.io_contract)
    });
    if canonical {
        rules.push(CrossModelRule::CanonicalEvent);
    }
    if groups.iter().any(|(_, group)| {
        group.len() > 1
            && group
                .iter()
                .any(|observation| observation.preserves_invariant_metrics)
    }) {
        rules.push(CrossModelRule::InvariantMetric);
    }
    if observations
        .iter()
        .any(|observation| !observation.tolerances.is_empty())
    {
        rules.push(CrossModelRule::MetricTolerance);
    }
    rules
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
