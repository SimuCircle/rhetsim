use rhetsim_ai2d_k230_perf::device::PerfSnapshot;
use rhetsim_ai2d_k230_perf::prepare::Ai2dWorkCounters;
use rhetsim_ai2d_k230_perf::report::*;

fn snapshot() -> PerfSnapshot {
    PerfSnapshot {
        work: Ai2dWorkCounters {
            jobs: 15,
            output_pixels: 172_800,
            pad_pixels: 134_400,
            taps: 691_200,
            src_bytes: 277_560,
            dst_bytes: 307_200,
            dma_reads: 1_620,
            dma_writes: 1_350,
        },
        jobs: 15,
        failed_jobs: 0,
        last_duration_ns: 111_000,
        pending: false,
    }
}

fn inputs<'a>(snapshot: &'a PerfSnapshot, config: &'a serde_json::Value) -> Inputs<'a> {
    Inputs {
        label: "ai-full",
        config,
        snapshot,
    }
}

#[test]
fn report_is_deterministic_and_digested() {
    let snapshot = snapshot();
    let config = serde_json::json!({});
    let first = build_json(&inputs(&snapshot, &config));
    let second = build_json(&inputs(&snapshot, &config));
    assert_eq!(first, second);
    let payload: serde_json::Value = serde_json::from_str(&first).expect("json");
    let digest = payload
        .get("digest")
        .and_then(|value| value.as_str())
        .expect("digest");
    let mut unsigned = payload.clone();
    unsigned.as_object_mut().unwrap().remove("digest");
    assert_eq!(digest, format!("fnv1a64:{:016x}", digest_of(&unsigned)));
    assert_eq!(payload["report"], "rhetsim-k230-ai2d-perf");
    assert_eq!(payload["schema"], 1);
    assert!(payload["models"]["ai2d"]["fast"].is_null());
}

#[test]
fn metrics_and_timing_identities_hold() {
    let snapshot = snapshot();
    let config = serde_json::json!({});
    let payload: serde_json::Value =
        serde_json::from_str(&build_json(&inputs(&snapshot, &config))).expect("json");
    let metrics = &payload["ai2d"]["metrics"];
    assert_eq!(metrics["taps"], 691_200u64);
    assert_eq!(
        metrics["dst_bytes"].as_u64().unwrap(),
        metrics["output_pixels"].as_u64().unwrap() + metrics["pad_pixels"].as_u64().unwrap()
    );
    assert_eq!(
        metrics["total_bytes"].as_u64().unwrap(),
        metrics["src_bytes"].as_u64().unwrap() + metrics["dst_bytes"].as_u64().unwrap()
    );
    let balanced = &payload["ai2d"]["timing"]["balanced"];
    assert_eq!(balanced["duration_ns"], 111_000u64);
    assert_eq!(
        balanced["duration_ns"].as_u64().unwrap(),
        balanced["core_ns"].as_u64().unwrap()
            + balanced["overhead_ns"].as_u64().unwrap()
            + balanced["stall_ns"].as_u64().unwrap()
    );
    let accurate = &payload["ai2d"]["timing"]["accurate"];
    assert!(accurate["duration_ns"].as_u64().unwrap() > balanced["duration_ns"].as_u64().unwrap());
    assert_eq!(payload["verification"]["source"], "performance");
    assert!(payload["verification"].get("functional_steps").is_none());
    assert!(payload["verification"].get("match").is_none());
}

#[test]
fn config_overrides_reach_both_levels() {
    let snapshot = snapshot();
    let config = serde_json::json!({ "clock_hz": 1_000_000_000u64 });
    let payload: serde_json::Value =
        serde_json::from_str(&build_json(&inputs(&snapshot, &config))).expect("json");
    assert_eq!(
        payload["models"]["ai2d"]["balanced"]["clock_hz"],
        1_000_000_000u64
    );
    assert_eq!(
        payload["models"]["ai2d"]["accurate"]["clock_hz"],
        1_000_000_000u64
    );
}

#[test]
fn markdown_covers_the_sections() {
    let snapshot = snapshot();
    let config = serde_json::json!({});
    let markdown = build_markdown(&inputs(&snapshot, &config));
    for text in [
        "# RhetSim K230 AI2D L1 performance report",
        "## Work",
        "## Timing",
        "## Assumptions",
        "balanced",
        "accurate",
        "IRQ 191",
    ] {
        assert!(markdown.contains(text), "missing {text}");
    }
}
