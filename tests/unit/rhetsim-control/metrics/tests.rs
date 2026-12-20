use rhetsim_control::evidence::canonical_sha256;
use rhetsim_control::metrics::*;
use rhetsim_kit::class::ModelDesc;
use serde_json::json;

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
    let canonical = MetricsBundle::from_units(vec![unit("a", true, vec![sample("jobs", 3, true)])]);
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
    use rhetsim_kit::backend::timing::FidelityLevel;
    use rhetsim_kit::class::ModelGuarantees;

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
