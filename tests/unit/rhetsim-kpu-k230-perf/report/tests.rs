use rhetsim_kpu_k230_perf::analyze::Analysis;
use rhetsim_kpu_k230_perf::report::*;
use rhetsim_kpu_k230_perf::work_counters::KpuInstructionCounts;
use rhetsim_kpu_k230_perf::work_counters::KpuWorkCounters;

fn sample_analysis() -> Analysis {
    Analysis {
        work: KpuWorkCounters {
            jobs: 12,
            instructions: 10_000,
            instruction_classes: KpuInstructionCounts {
                scalar: 4_000,
                control: 2_000,
                l2: 1_000,
                conv: 1_500,
                mfu: 1_000,
                pdp: 500,
            },
            macs: 1_000_000,
            mfu_elements: 20_000,
            pdp_elements: 10_000,
            act0_elements: 5_000,
            l2_read_bytes: 300_000,
            l2_write_bytes: 200_000,
            ddr_read_bytes: 100_000,
            ddr_write_bytes: 50_000,
            fetch_bytes: 40_000,
        },
        functional_steps: 10_000,
        replay_steps: 10_000,
        jobs: 12,
    }
}

fn sample_inputs<'a>(config: &'a serde_json::Value, analysis: &'a Analysis) -> Inputs<'a> {
    Inputs {
        label: "ai-full",
        config,
        analysis,
        source: ReportSource::Functional,
        failed_jobs: 0,
    }
}

#[test]
fn json_is_deterministic_and_digest_matches() {
    let config = serde_json::Value::Null;
    let analysis = sample_analysis();
    let inputs = sample_inputs(&config, &analysis);
    let first = build_json(&inputs);
    let second = build_json(&inputs);
    assert_eq!(first, second, "report JSON must be byte-identical");

    let mut value: serde_json::Value = serde_json::from_str(&first).expect("json");
    let digest = value["digest"].as_str().expect("digest").to_string();
    value.as_object_mut().expect("object").remove("digest");
    let canonical = serde_json::to_string(&value).expect("canonical");
    assert_eq!(
        digest,
        format!("fnv1a64:{:016x}", fnv1a64(canonical.as_bytes()))
    );
}

#[test]
fn payload_has_levels_verification_and_consistent_counters() {
    let config = serde_json::Value::Null;
    let analysis = sample_analysis();
    let value: serde_json::Value =
        serde_json::from_str(&build_json(&sample_inputs(&config, &analysis))).expect("json");
    assert_eq!(value["report"], "rhetsim-k230-perf");
    assert_eq!(value["schema"], 2);
    assert_eq!(value["verification"]["source"], "functional");
    assert_eq!(value["levels"][0], "fast");
    assert_eq!(value["levels"][1], "balanced");
    assert_eq!(value["levels"][2], "accurate");
    assert!(value["models"]["kpu"]["fast"].is_null());
    assert!(value["kpu"]["timing"]["fast"].is_null());
    assert_eq!(value["verification"]["jobs"], 12);
    assert_eq!(value["verification"]["functional_steps"], 10_000);
    assert_eq!(value["verification"]["replay_steps"], 10_000);
    assert_eq!(value["verification"]["match"], true);
    for level in ["balanced", "accurate"] {
        let breakdown = &value["kpu"]["timing"][level];
        assert_eq!(breakdown["jobs"], 12);
        assert_eq!(breakdown["macs"], value["kpu"]["metrics"]["macs"]);
        assert_eq!(breakdown["l2_bytes"], value["kpu"]["metrics"]["l2_bytes"]);
        assert_eq!(breakdown["ddr_bytes"], value["kpu"]["metrics"]["ddr_bytes"]);
        let duration = breakdown["duration_ns"].as_u64().expect("duration");
        let core = breakdown["core_ns"].as_u64().expect("core");
        let overhead = breakdown["overhead_ns"].as_u64().expect("overhead");
        let stall = breakdown["stall_ns"].as_u64().expect("stall");
        assert_eq!(duration, core + overhead + stall);
        assert!(duration > 0);
    }
    let balanced = value["kpu"]["timing"]["balanced"]["duration_ns"]
        .as_u64()
        .expect("balanced");
    let accurate = value["kpu"]["timing"]["accurate"]["duration_ns"]
        .as_u64()
        .expect("accurate");
    assert!(accurate >= balanced);
}

#[test]
fn performance_source_has_no_functional_oracle() {
    let config = serde_json::Value::Null;
    let analysis = sample_analysis();
    let inputs = Inputs {
        source: ReportSource::Performance,
        failed_jobs: 3,
        ..sample_inputs(&config, &analysis)
    };
    let value: serde_json::Value = serde_json::from_str(&build_json(&inputs)).expect("json");
    assert_eq!(value["verification"]["source"], "performance");
    assert!(value["verification"]["functional_steps"].is_null());
    assert!(value["verification"]["match"].is_null());
    assert_eq!(value["verification"]["replay_steps"], 10_000);
    assert_eq!(value["verification"]["failed_jobs"], 3);
}

#[test]
fn calibration_targets_and_error_formula() {
    let config = serde_json::Value::Null;
    let analysis = sample_analysis();
    let value: serde_json::Value =
        serde_json::from_str(&build_json(&sample_inputs(&config, &analysis))).expect("json");
    let networks = value["kpu"]["calibration"]["networks"]
        .as_array()
        .expect("networks");
    assert_eq!(networks.len(), 3);
    assert_eq!(networks[0]["network"], "resnet50");
    assert_eq!(networks[0]["target_fps"], 85);
    assert_eq!(networks[1]["target_fps"], 670);
    assert_eq!(networks[2]["target_fps"], 38);
    for network in networks {
        let macs = network["macs"].as_u64().expect("macs");
        let target = network["target_fps"].as_u64().expect("target");
        let implied = network["implied_gmac_s"].as_u64().expect("implied");
        assert_eq!(implied, target * macs / 1_000_000_000);
        let fps = network["levels"]["balanced"]["modeled_fps_milli"]
            .as_u64()
            .expect("fps");
        let error = network["levels"]["balanced"]["error_permille"]
            .as_i64()
            .expect("error");
        let expected =
            (i128::from(fps) - i128::from(target) * 1000) * 1000 / (i128::from(target) * 1000);
        assert_eq!(i128::from(error), expected);
        assert!(fps > 0);
    }
}

#[test]
fn config_overrides_apply_to_both_levels() {
    let config = serde_json::json!({
        "clock_hz": 1_600_000_000u64,
        "macs_per_cycle": 256u64,
        "array_utilization_permille": 250u64,
        "ddr_bytes_per_ns": 16u64,
    });
    let analysis = sample_analysis();
    let value: serde_json::Value =
        serde_json::from_str(&build_json(&sample_inputs(&config, &analysis))).expect("json");
    assert_eq!(
        value["models"]["kpu"]["balanced"]["clock_hz"],
        1_600_000_000u64
    );
    assert_eq!(value["models"]["kpu"]["balanced"]["macs_per_cycle"], 256);
    assert_eq!(
        value["models"]["kpu"]["accurate"]["array_utilization_permille"],
        250
    );
    assert_eq!(value["models"]["kpu"]["accurate"]["ddr_bytes_per_ns"], 16);
}

#[test]
fn wording_matches_uncalibrated_evidence_metadata() {
    let config = serde_json::Value::Null;
    let analysis = sample_analysis();
    let inputs = sample_inputs(&config, &analysis);
    let json: serde_json::Value = serde_json::from_str(&build_json(&inputs)).expect("json");
    let assumptions = json["assumptions"].as_array().expect("assumptions");
    assert!(assumptions.iter().any(|line| line
        .as_str()
        .is_some_and(|text| text.contains("not calibrated"))));
    assert!(!assumptions.iter().any(|line| line
        .as_str()
        .is_some_and(|text| text.contains("at a calibrated utilization"))));
    let markdown = build_markdown(&inputs);
    assert!(markdown.contains("not calibrated to silicon"));
    assert!(markdown.contains("Datasheet target comparison"));
    assert!(!markdown.contains("Datasheet calibration"));
    assert!(!markdown.contains("assumptions calibrated to"));
}

#[test]
fn markdown_covers_the_sections() {
    let config = serde_json::Value::Null;
    let analysis = sample_analysis();
    let markdown = build_markdown(&sample_inputs(&config, &analysis));
    for needle in [
        "K230 KPU L1 performance report",
        "Independent replay",
        "fast",
        "balanced",
        "accurate",
        "resnet50",
        "mobilenetv2",
        "yolov5s",
        "LPDDR3",
        "fnv1a64:",
    ] {
        assert!(markdown.contains(needle), "missing {needle}");
    }
}
