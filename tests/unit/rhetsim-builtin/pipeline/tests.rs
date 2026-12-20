use rhetsim_ai2d_k230_perf::Ai2dWorkCounters;
use rhetsim_builtin::pipeline::*;
use rhetsim_kpu_k230_perf::KpuInstructionCounts;
use rhetsim_kpu_k230_perf::KpuWorkCounters;

fn ai2d_work_n(frames: u64) -> Ai2dWorkCounters {
    let f = frames;
    Ai2dWorkCounters {
        jobs: 15 * f,
        output_pixels: 172_800 * f,
        pad_pixels: 134_400 * f,
        taps: 691_200 * f,
        src_bytes: 1_371_600 * f,
        dst_bytes: 307_200 * f,
        dma_reads: 5_400 * f,
        dma_writes: 4_800 * f,
    }
}

fn kpu_work_n(frames: u64) -> KpuWorkCounters {
    let f = frames;
    KpuWorkCounters {
        jobs: 31 * f,
        instructions: 43_547 * f,
        instruction_classes: KpuInstructionCounts {
            scalar: 6_883 * f,
            control: 12_772 * f,
            l2: 93 * f,
            conv: 3_440 * f,
            mfu: 20_359 * f,
            pdp: 0,
        },
        macs: 470_185_986 * f,
        mfu_elements: 1_344_000 * f,
        pdp_elements: 0,
        act0_elements: 3_301_136 * f,
        l2_read_bytes: 561_295_084 * f,
        l2_write_bytes: 162_012_104 * f,
        ddr_read_bytes: 4_309_180 * f,
        ddr_write_bytes: 2_153_600 * f,
        fetch_bytes: 247_460 * f,
    }
}

fn snapshots(
    frames: u64,
) -> (
    rhetsim_kpu_k230_perf::PerfSnapshot,
    rhetsim_ai2d_k230_perf::PerfSnapshot,
) {
    (
        rhetsim_kpu_k230_perf::PerfSnapshot {
            work: kpu_work_n(frames),
            jobs: 31 * frames,
            failed_jobs: 0,
            replay_steps: 43_547 * frames,
            last_duration_ns: 0,
            pending: false,
        },
        rhetsim_ai2d_k230_perf::PerfSnapshot {
            work: ai2d_work_n(frames),
            jobs: 15 * frames,
            failed_jobs: 0,
            last_duration_ns: 0,
            pending: false,
        },
    )
}

fn inputs<'a>(
    kpu: &'a rhetsim_kpu_k230_perf::PerfSnapshot,
    ai2d: &'a rhetsim_ai2d_k230_perf::PerfSnapshot,
    config: &'a serde_json::Value,
    frames: u64,
) -> Inputs<'a> {
    Inputs {
        label: "pipeline-full",
        frames,
        kpu_config: config,
        ai2d_config: config,
        kpu,
        ai2d,
    }
}

#[test]
fn single_frame_matches_the_k7_numbers() {
    let (kpu, ai2d) = snapshots(1);
    let config = serde_json::json!({});
    let summary = summarize(&inputs(&kpu, &ai2d, &config, 1)).expect("summary");
    assert_eq!(summary.frames, 1);
    assert_eq!(summary.ai2d_jobs, 15);
    assert_eq!(summary.kpu_jobs, 31);
    assert_eq!(summary.balanced_ai2d_ns, 214_350);
    assert_eq!(summary.balanced_kpu_ns, 5_652_388);
    assert_eq!(summary.balanced_ns, 5_866_738);
    assert_eq!(summary.balanced_fps_milli, 170_452);
    assert_eq!(summary.balanced_overlapped_ns, 5_652_388);
    assert_eq!(summary.balanced_overlapped_fps_milli, 176_916);
    assert_eq!(summary.accurate_ai2d_ns, 322_350);
    assert_eq!(summary.accurate_kpu_ns, 6_463_336);
    assert_eq!(summary.accurate_ns, 6_785_686);
    assert_eq!(summary.accurate_fps_milli, 147_369);
    assert_eq!(summary.accurate_overlapped_ns, 6_463_336);
    assert_eq!(summary.accurate_overlapped_fps_milli, 154_718);
}

#[test]
fn multi_frame_aggregates_and_keeps_per_frame_values() {
    let (kpu, ai2d) = snapshots(2);
    let config = serde_json::json!({});
    let payload: serde_json::Value =
        serde_json::from_str(&build_json(&inputs(&kpu, &ai2d, &config, 2)).expect("json"))
            .expect("parse");
    assert_eq!(payload["schema"], 2);
    assert_eq!(payload["frames"], 2);
    assert_eq!(payload["stages"]["ai2d"]["jobs"], 30);
    assert_eq!(payload["stages"]["kpu"]["jobs"], 62);
    assert_eq!(
        payload["stages"]["ai2d"]["timing"]["balanced"]["duration_ns"],
        428_700
    );
    assert_eq!(
        payload["stages"]["ai2d"]["timing"]["accurate"]["duration_ns"],
        644_700
    );
    assert_eq!(
        payload["stages"]["kpu"]["timing"]["balanced"]["duration_ns"],
        11_304_775
    );
    assert_eq!(
        payload["stages"]["kpu"]["timing"]["accurate"]["duration_ns"],
        12_926_670
    );
    assert_eq!(
        payload["stages"]["ai2d"]["per_frame"]["timing"]["balanced"]["duration_ns"],
        214_350
    );
    assert_eq!(
        payload["stages"]["kpu"]["per_frame"]["timing"]["balanced"]["duration_ns"],
        5_652_388
    );
    assert_eq!(payload["pipeline"]["balanced"]["duration_ns"], 5_866_738);
    assert_eq!(
        payload["steady_state"]["balanced"]["overlapped_ns"],
        5_652_388
    );
}

#[test]
fn three_frames_add_aggregate_queue_stall() {
    let (kpu, ai2d) = snapshots(3);
    let config = serde_json::json!({});
    let payload: serde_json::Value =
        serde_json::from_str(&build_json(&inputs(&kpu, &ai2d, &config, 3)).expect("json"))
            .expect("parse");
    assert_eq!(payload["stages"]["kpu"]["jobs"], 93);
    assert_eq!(
        payload["stages"]["kpu"]["timing"]["balanced"]["stall_ns"],
        2_900
    );
    assert_eq!(
        payload["stages"]["kpu"]["timing"]["balanced"]["duration_ns"],
        16_960_063
    );
    assert_eq!(
        payload["stages"]["kpu"]["timing"]["accurate"]["duration_ns"],
        19_392_906
    );
    assert_eq!(
        payload["stages"]["kpu"]["per_frame"]["timing"]["balanced"]["stall_ns"],
        0
    );
    assert_eq!(
        payload["stages"]["kpu"]["per_frame"]["timing"]["balanced"]["duration_ns"],
        5_652_388
    );
}

#[test]
fn rejects_work_not_divisible_by_frames() {
    let (kpu, ai2d) = snapshots(2);
    let mut work = ai2d.work;
    work.output_pixels -= 1;
    let ai2d = rhetsim_ai2d_k230_perf::PerfSnapshot { work, ..ai2d };
    let config = serde_json::json!({});
    let error = build_json(&inputs(&kpu, &ai2d, &config, 2)).expect_err("non-divisible");
    assert!(error.contains("ai2d.output_pixels"), "{error}");
}

#[test]
fn report_is_deterministic_and_digested() {
    let (kpu, ai2d) = snapshots(1);
    let config = serde_json::json!({});
    let first = build_json(&inputs(&kpu, &ai2d, &config, 1)).expect("json");
    let second = build_json(&inputs(&kpu, &ai2d, &config, 1)).expect("json");
    assert_eq!(first, second);
    let payload: serde_json::Value = serde_json::from_str(&first).expect("json");
    let digest = payload
        .get("digest")
        .and_then(|value| value.as_str())
        .expect("digest");
    let mut unsigned = payload.clone();
    unsigned.as_object_mut().unwrap().remove("digest");
    assert_eq!(digest, format!("fnv1a64:{:016x}", digest_of(&unsigned)));
    assert_eq!(payload["report"], "rhetsim-k230-pipeline-perf");
    assert_eq!(payload["schema"], 2);
    assert_eq!(payload["stage_order"], serde_json::json!(["ai2d", "kpu"]));
    assert!(payload["pipeline"]["fast"].is_null());
    assert!(payload["steady_state"]["fast"].is_null());
    assert!(payload["models"]["ai2d"]["fast"].is_null());
}

#[test]
fn steady_state_matches_the_per_frame_rows() {
    let (kpu, ai2d) = snapshots(3);
    let config = serde_json::json!({});
    let payload: serde_json::Value =
        serde_json::from_str(&build_json(&inputs(&kpu, &ai2d, &config, 3)).expect("json"))
            .expect("parse");
    for level in ["balanced", "accurate"] {
        let row = &payload["steady_state"][level];
        let pipeline = &payload["pipeline"][level];
        assert_eq!(row["ai2d_ns"], pipeline["ai2d_ns"]);
        assert_eq!(row["kpu_ns"], pipeline["kpu_ns"]);
        assert_eq!(row["serialized_ns"], pipeline["duration_ns"]);
        assert_eq!(
            row["overlapped_ns"].as_u64().unwrap(),
            row["ai2d_ns"]
                .as_u64()
                .unwrap()
                .max(row["kpu_ns"].as_u64().unwrap())
        );
        assert_eq!(
            row["serialized_fps_milli"].as_u64().unwrap(),
            1_000_000_000_000u64 / row["serialized_ns"].as_u64().unwrap()
        );
        assert_eq!(
            row["overlapped_fps_milli"].as_u64().unwrap(),
            1_000_000_000_000u64 / row["overlapped_ns"].as_u64().unwrap()
        );
        assert_eq!(row["bound"], "kpu");
    }
}

#[test]
fn config_overrides_reach_both_stage_models() {
    let (kpu, ai2d) = snapshots(1);
    let config = serde_json::json!({ "clock_hz": 1_000_000_000u64 });
    let payload: serde_json::Value =
        serde_json::from_str(&build_json(&inputs(&kpu, &ai2d, &config, 1)).expect("json"))
            .expect("parse");
    assert_eq!(
        payload["models"]["ai2d"]["balanced"]["clock_hz"],
        1_000_000_000u64
    );
    assert_eq!(
        payload["models"]["kpu"]["accurate"]["clock_hz"],
        1_000_000_000u64
    );
}

#[test]
fn markdown_covers_the_sections() {
    let (kpu, ai2d) = snapshots(3);
    let config = serde_json::json!({});
    let markdown = build_markdown(&inputs(&kpu, &ai2d, &config, 3)).expect("markdown");
    for text in [
        "# RhetSim K230 AI2D -> KPU pipeline performance report",
        "## Per-frame latency (serialized)",
        "## Steady state",
        "## Aggregate stages",
        "balanced",
        "accurate",
        "5866738",
        "16960063",
    ] {
        assert!(markdown.contains(text), "missing {text}");
    }
}
