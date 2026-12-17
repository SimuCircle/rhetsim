//! Per-component metrics snapshot for the A6 evidence bundle (MT1).
//!
//! Metrics are sampled from each realized unit's [`MetricsSource`].  A unit's
//! samples are canonical when its resolved model declares
//! `ModelGuarantees::deterministic`; observed samples are kept in
//! `metrics.json` with `canonical = false` and excluded from the metrics and
//! evidence digests.

use crate::evidence::{canonical_json, canonical_sha256};
use rhetsim_core::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};
use rhetsim_kit::class::ModelDesc;
use rhetsim_kit::ComponentCatalog;
use rhetsim_realizer::Platform;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Metrics schema version written to `metrics.json`.
pub const METRICS_SCHEMA_VERSION: u32 = 1;

/// Model metadata resolved for one realized component instance.
#[derive(Clone, Debug)]
pub struct UnitModelInfo {
    /// Resolved model name, when the class declares one.
    pub model: Option<String>,
    /// Resolved fidelity level name.
    pub fidelity: Option<String>,
    /// Whether the model guarantees deterministic metrics.
    pub deterministic: bool,
}

/// One declared metric in a unit snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MetricDescriptorRecord {
    pub(crate) name: String,
    pub(crate) unit: &'static str,
    pub(crate) kind: &'static str,
    pub(crate) invariant: bool,
    pub(crate) description: String,
}

/// One sampled metric value in a unit snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MetricSampleRecord {
    pub(crate) name: String,
    pub(crate) value: u64,
    pub(crate) canonical: bool,
}

/// Metrics for one realized unit.
#[derive(Clone, Debug)]
pub(crate) struct MetricUnitRecord {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) domain: String,
    pub(crate) model: Option<String>,
    pub(crate) fidelity: Option<String>,
    pub(crate) deterministic: bool,
    pub(crate) descriptors: Vec<MetricDescriptorRecord>,
    pub(crate) samples: Vec<MetricSampleRecord>,
}

/// A complete metrics snapshot plus its canonical digest.
#[derive(Clone, Debug)]
pub struct MetricsBundle {
    document: Value,
    canonical_digest: String,
    unit_count: usize,
    descriptor_count: usize,
    canonical_samples: usize,
    observed_samples: usize,
}

impl MetricsBundle {
    /// An empty metrics snapshot (no unit exposed a metrics source).
    pub fn empty() -> Self {
        Self::from_units(Vec::new())
    }

    pub(crate) fn from_units(mut units: Vec<MetricUnitRecord>) -> Self {
        units.sort_by(|left, right| left.id.cmp(&right.id));
        let canonical_samples: usize = units
            .iter()
            .flat_map(|unit| unit.samples.iter())
            .filter(|sample| sample.canonical)
            .count();
        let observed_samples: usize = units
            .iter()
            .flat_map(|unit| unit.samples.iter())
            .filter(|sample| !sample.canonical)
            .count();
        let descriptor_count: usize = units.iter().map(|unit| unit.descriptors.len()).sum();
        let aggregates = aggregate_samples(&units);

        let canonical_body = canonical_projection_from_parts(&units, &aggregates);
        let canonical_digest = canonical_sha256(&canonical_body);
        let mut document = json!({
            "schema_version": METRICS_SCHEMA_VERSION,
            "units": units.iter().map(unit_json).collect::<Vec<_>>(),
            "aggregate": aggregates
                .iter()
                .map(|(name, value, canonical)| json!({
                    "name": name,
                    "value": value,
                    "canonical": canonical,
                }))
                .collect::<Vec<_>>(),
            "canonical_samples": canonical_samples,
            "observed_samples": observed_samples,
        });
        if let Some(object) = document.as_object_mut() {
            object.insert("digest_alg".to_string(), json!("sha256"));
            object.insert("digest".to_string(), json!(canonical_digest));
        }
        Self {
            document,
            canonical_digest,
            unit_count: units.len(),
            descriptor_count,
            canonical_samples,
            observed_samples,
        }
    }

    /// The metrics JSON document, including observed samples.
    pub fn document(&self) -> &Value {
        &self.document
    }

    /// Pretty JSON representation written to `metrics.json`.
    pub fn to_json_pretty(&self) -> String {
        let mut text =
            serde_json::to_string_pretty(&self.document).unwrap_or_else(|_| "{}".to_string());
        text.push('\n');
        text
    }

    /// Canonical SHA-256 digest over deterministic descriptors/samples.
    pub fn canonical_digest(&self) -> &str {
        &self.canonical_digest
    }

    /// Number of units that exposed a metrics source.
    pub fn unit_count(&self) -> usize {
        self.unit_count
    }

    /// Number of metric descriptors across units.
    pub fn descriptor_count(&self) -> usize {
        self.descriptor_count
    }

    /// Number of canonical samples.
    pub fn canonical_sample_count(&self) -> usize {
        self.canonical_samples
    }

    /// Number of observed (non-canonical) samples.
    pub fn observed_sample_count(&self) -> usize {
        self.observed_samples
    }
}

fn metric_unit_name(unit: MetricUnit) -> &'static str {
    match unit {
        MetricUnit::Count => "count",
        MetricUnit::Bytes => "bytes",
        MetricUnit::Nanoseconds => "nanoseconds",
        MetricUnit::Pixels => "pixels",
        MetricUnit::Taps => "taps",
    }
}

fn metric_kind_name(kind: MetricKind) -> &'static str {
    match kind {
        MetricKind::Counter => "counter",
        MetricKind::Gauge => "gauge",
    }
}

fn descriptor_json(descriptor: &MetricDescriptorRecord) -> Value {
    json!({
        "name": descriptor.name,
        "unit": descriptor.unit,
        "kind": descriptor.kind,
        "invariant": descriptor.invariant,
        "description": descriptor.description,
    })
}

fn unit_json(unit: &MetricUnitRecord) -> Value {
    json!({
        "id": unit.id,
        "kind": unit.kind,
        "domain": unit.domain,
        "model": unit.model,
        "fidelity": unit.fidelity,
        "deterministic": unit.deterministic,
        "canonical": unit.deterministic,
        "descriptors": unit.descriptors.iter().map(descriptor_json).collect::<Vec<_>>(),
        "samples": unit
            .samples
            .iter()
            .map(|sample| json!({
                "name": sample.name,
                "value": sample.value,
                "canonical": sample.canonical,
            }))
            .collect::<Vec<_>>(),
    })
}

fn canonical_unit_json(unit: &MetricUnitRecord) -> Value {
    json!({
        "id": unit.id,
        "kind": unit.kind,
        "domain": unit.domain,
        "model": unit.model,
        "fidelity": unit.fidelity,
        "deterministic": unit.deterministic,
        "canonical": unit.deterministic,
        "descriptors": unit.descriptors.iter().map(descriptor_json).collect::<Vec<_>>(),
        "samples": unit
            .samples
            .iter()
            .filter(|sample| sample.canonical)
            .map(|sample| json!({
                "name": sample.name,
                "value": sample.value,
                "canonical": sample.canonical,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Sum samples by contract name and canonical flag.
fn aggregate_samples(units: &[MetricUnitRecord]) -> Vec<(String, u64, bool)> {
    let mut totals = BTreeMap::<(String, bool), u64>::new();
    for unit in units {
        for sample in &unit.samples {
            *totals
                .entry((sample.name.clone(), sample.canonical))
                .or_default() += sample.value;
        }
    }
    let mut entries: Vec<_> = totals
        .into_iter()
        .map(|((name, canonical), value)| (name, value, canonical))
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.2.cmp(&left.2)));
    entries
}

fn canonical_projection_from_parts(
    units: &[MetricUnitRecord],
    aggregates: &[(String, u64, bool)],
) -> Value {
    json!({
        "schema_version": METRICS_SCHEMA_VERSION,
        "units": units.iter().map(canonical_unit_json).collect::<Vec<_>>(),
        "aggregate": aggregates
            .iter()
            .filter(|(_, _, canonical)| *canonical)
            .map(|(name, value, canonical)| json!({
                "name": name,
                "value": value,
                "canonical": canonical,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Whether a `metrics.json` document contains any observed sample.
pub(crate) fn has_observed_samples(document: &Value) -> bool {
    document
        .get("observed_samples")
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 0)
        || document
            .get("units")
            .and_then(Value::as_array)
            .is_some_and(|units| {
                units.iter().any(|unit| {
                    unit.get("samples")
                        .and_then(Value::as_array)
                        .is_some_and(|samples| {
                            samples
                                .iter()
                                .any(|sample| sample.get("canonical") == Some(&Value::Bool(false)))
                        })
                })
            })
}

/// Reconstruct the canonical projection used by the metrics digest.
pub(crate) fn canonical_projection(document: &Value) -> Option<Value> {
    let schema_version = document.get("schema_version")?.clone();
    let units = document.get("units")?.as_array()?;
    let proj_units: Vec<Value> = units
        .iter()
        .map(|unit| {
            let mut projected = unit.clone();
            if let Some(samples) = unit.get("samples").and_then(Value::as_array) {
                let kept: Vec<Value> = samples
                    .iter()
                    .filter(|sample| sample.get("canonical") != Some(&Value::Bool(false)))
                    .cloned()
                    .collect();
                if let Some(object) = projected.as_object_mut() {
                    object.insert("samples".to_string(), Value::Array(kept));
                }
            }
            projected
        })
        .collect();
    let aggregate = document
        .get("aggregate")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| entry.get("canonical") != Some(&Value::Bool(false)))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(json!({
        "schema_version": schema_version,
        "units": proj_units,
        "aggregate": aggregate,
    }))
}

/// Convert one `MetricDesc` into its evidence record.
fn descriptor_record(desc: &MetricDesc) -> MetricDescriptorRecord {
    MetricDescriptorRecord {
        name: desc.name.to_string(),
        unit: metric_unit_name(desc.unit),
        kind: metric_kind_name(desc.kind),
        invariant: desc.invariant,
        description: desc.description.to_string(),
    }
}

fn sample_record(sample: &MetricSample, canonical: bool) -> MetricSampleRecord {
    MetricSampleRecord {
        name: sample.name.to_string(),
        value: sample.value,
        canonical,
    }
}

fn model_is_deterministic(model: Option<&ModelDesc>) -> bool {
    model.is_some_and(|model| model.guarantees.deterministic)
}

/// Resolve model metadata for every realized component instance.
pub(crate) fn collect_unit_models(
    platform: &Platform,
    catalog: &ComponentCatalog,
) -> BTreeMap<String, UnitModelInfo> {
    let mut models = BTreeMap::new();
    for domain in &platform.domains {
        for component in &domain.components {
            let level = platform
                .fidelity
                .get(component.id.as_str())
                .copied()
                .unwrap_or_default();
            let model = catalog
                .get(&component.class_kind)
                .and_then(|class| class.model_for(level).or_else(|| class.models.first()));
            models.insert(
                component.id.to_string(),
                UnitModelInfo {
                    model: model.map(|model| model.name.clone()),
                    fidelity: Some(level.name().to_string()),
                    deterministic: model_is_deterministic(model),
                },
            );
        }
    }
    models
}

/// Sample every realized unit that exposes a [`MetricsSource`].
pub(crate) fn collect_metrics(
    platform: &Platform,
    models: &BTreeMap<String, UnitModelInfo>,
) -> MetricsBundle {
    let mut units = Vec::new();
    for domain in &platform.domains {
        for unit in domain.units.inner().all_units() {
            let Ok(guard) = unit.lock() else {
                continue;
            };
            let Some(source) = guard.metrics_source() else {
                continue;
            };
            units.push(snapshot_unit(
                domain.path.as_str(),
                guard.id().as_str(),
                guard.kind(),
                source,
                models,
            ));
        }
    }
    MetricsBundle::from_units(units)
}

fn snapshot_unit(
    domain: &str,
    id: &str,
    kind: &str,
    source: &dyn MetricsSource,
    models: &BTreeMap<String, UnitModelInfo>,
) -> MetricUnitRecord {
    let info = models.get(id);
    // An undeclared model is observed by default: only an explicitly
    // deterministic model may put metrics into canonical evidence.
    let deterministic = info.is_some_and(|info| info.deterministic);
    let descriptors = source
        .metric_descs()
        .iter()
        .map(descriptor_record)
        .collect();
    let samples = source
        .sample_metrics()
        .iter()
        .map(|sample| sample_record(sample, deterministic))
        .collect();
    MetricUnitRecord {
        id: id.to_string(),
        kind: kind.to_string(),
        domain: domain.to_string(),
        model: info.and_then(|info| info.model.clone()),
        fidelity: info.and_then(|info| info.fidelity.clone()),
        deterministic,
        descriptors,
        samples,
    }
}

/// Canonical projection bytes for a metrics document with observed samples.
pub(crate) fn canonical_artifact_bytes(document: &Value) -> Option<(u64, String)> {
    let projection = canonical_projection(document)?;
    let text = canonical_json(&projection);
    Some((
        text.len() as u64,
        rhetsim_core::digest::sha256_prefixed(text.as_bytes()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(name: &'static str, invariant: bool) -> MetricDescriptorRecord {
        MetricDescriptorRecord {
            name: name.to_string(),
            unit: "count",
            kind: "counter",
            invariant,
            description: "test metric".to_string(),
        }
    }

    fn sample(name: &str, value: u64, canonical: bool) -> MetricSampleRecord {
        MetricSampleRecord {
            name: name.to_string(),
            value,
            canonical,
        }
    }

    fn unit(id: &str, deterministic: bool, samples: Vec<MetricSampleRecord>) -> MetricUnitRecord {
        MetricUnitRecord {
            id: id.to_string(),
            kind: "test-kind".to_string(),
            domain: "root".to_string(),
            model: Some("functional".to_string()),
            fidelity: Some("functional".to_string()),
            deterministic,
            descriptors: vec![desc("jobs", true)],
            samples,
        }
    }

    #[test]
    fn canonical_samples_enter_digest_and_observed_do_not() {
        let canonical =
            MetricsBundle::from_units(vec![unit("a", true, vec![sample("jobs", 3, true)])]);
        let observed_a = MetricsBundle::from_units(vec![
            unit("a", true, vec![sample("jobs", 3, true)]),
            unit("b", false, vec![sample("jobs", 9, false)]),
        ]);
        let observed_b = MetricsBundle::from_units(vec![
            unit("a", true, vec![sample("jobs", 3, true)]),
            unit("b", false, vec![sample("jobs", 42, false)]),
        ]);
        assert_eq!(observed_a.canonical_digest(), observed_b.canonical_digest());
        assert_ne!(canonical.canonical_digest(), observed_a.canonical_digest());
        assert_eq!(observed_a.canonical_sample_count(), 1);
        assert_eq!(observed_a.observed_sample_count(), 1);
        assert_eq!(
            observed_a.canonical_digest(),
            canonical_sha256(&canonical_projection(observed_a.document()).unwrap())
        );
        let document = observed_a.document();
        assert_eq!(
            document["units"][1]["samples"][0]["canonical"],
            json!(false)
        );
        assert_eq!(document["aggregate"][0]["name"], json!("jobs"));
        assert!(has_observed_samples(document));
    }

    #[test]
    fn aggregates_by_contract_name() {
        let bundle = MetricsBundle::from_units(vec![
            unit("a", true, vec![sample("jobs", 2, true)]),
            unit("b", true, vec![sample("jobs", 5, true)]),
        ]);
        assert_eq!(
            bundle.document()["aggregate"],
            json!([{"name": "jobs", "value": 7, "canonical": true}])
        );
        assert_eq!(bundle.unit_count(), 2);
        assert_eq!(bundle.descriptor_count(), 2);
        assert_eq!(bundle.canonical_sample_count(), 2);
    }

    #[test]
    fn undeclared_model_metrics_are_observed() {
        use rhetsim_kit::class::ModelGuarantees;
        use rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel;

        let functional = ModelDesc::new("functional", FidelityLevel::Functional);
        let host_driven =
            ModelDesc::new("kvm", FidelityLevel::Functional).guarantees(ModelGuarantees {
                deterministic: false,
                ..ModelGuarantees::FUNCTIONAL
            });
        assert!(!model_is_deterministic(None));
        assert!(model_is_deterministic(Some(&functional)));
        assert!(!model_is_deterministic(Some(&host_driven)));
    }

    #[test]
    fn empty_bundle_is_valid_and_digested() {
        let bundle = MetricsBundle::empty();
        assert_eq!(bundle.document()["schema_version"], json!(1));
        assert_eq!(bundle.document()["units"], json!([]));
        assert_eq!(bundle.document()["digest_alg"], json!("sha256"));
        assert_eq!(
            bundle.document()["digest"],
            json!(bundle.canonical_digest())
        );
    }
}
