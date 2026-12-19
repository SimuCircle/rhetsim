use rhetsim_core::metrics::*;

#[test]
fn sample_finds_named_metric() {
    let samples = [MetricSample {
        name: "jobs",
        value: 3,
    }];
    assert_eq!(sample(&samples, "jobs"), Some(3));
    assert_eq!(sample(&samples, "missing"), None);
}

#[test]
fn metric_names_serialize_as_stable_strings() {
    let desc = MetricDesc {
        name: "kpu_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "replayed KPU steps",
    };
    let json = serde_json::to_value(desc).expect("serialize metric desc");
    assert_eq!(json["unit"], "count");
    assert_eq!(json["kind"], "counter");
    assert_eq!(json["invariant"], true);
}
