use rhetsim_ai2d_k230_perf::Ai2dWorkCounters;
use rhetsim_builtin::profile::*;
use rhetsim_builtin::rhetsim_kit::ProfileComposer;
use rhetsim_core::profile::CompositeReportRequest;
use rhetsim_core::profile::CompositeStage;
use rhetsim_kpu_k230_perf::KpuInstructionCounts;
use rhetsim_kpu_k230_perf::KpuWorkCounters;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn temp_dir() -> std::path::PathBuf {
    let index = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "rhetsim-builtin-profile-{}-{index}",
        std::process::id()
    ))
}

fn kpu_snapshot() -> rhetsim_kpu_k230_perf::PerfSnapshot {
    rhetsim_kpu_k230_perf::PerfSnapshot {
        work: KpuWorkCounters {
            jobs: 31,
            instructions: 43_547,
            instruction_classes: KpuInstructionCounts {
                scalar: 6_883,
                control: 12_772,
                l2: 93,
                conv: 3_440,
                mfu: 20_359,
                pdp: 0,
            },
            macs: 470_185_986,
            mfu_elements: 1_344_000,
            pdp_elements: 0,
            act0_elements: 3_301_136,
            l2_read_bytes: 561_295_084,
            l2_write_bytes: 162_012_104,
            ddr_read_bytes: 4_309_180,
            ddr_write_bytes: 2_153_600,
            fetch_bytes: 247_460,
        },
        jobs: 31,
        failed_jobs: 0,
        replay_steps: 43_547,
        last_duration_ns: 0,
        pending: false,
    }
}

fn ai2d_snapshot() -> rhetsim_ai2d_k230_perf::PerfSnapshot {
    rhetsim_ai2d_k230_perf::PerfSnapshot {
        work: Ai2dWorkCounters {
            jobs: 15,
            output_pixels: 172_800,
            pad_pixels: 134_400,
            taps: 691_200,
            src_bytes: 1_371_600,
            dst_bytes: 307_200,
            dma_reads: 5_400,
            dma_writes: 4_800,
        },
        jobs: 15,
        failed_jobs: 0,
        last_duration_ns: 0,
        pending: false,
    }
}

#[test]
fn profile_composers_are_self_registered() {
    let composers = profile_composers();
    assert!(
        composers
            .iter()
            .any(|composer| composer.profile_key() == "pipeline"),
        "pipeline composer was not discovered through the registration slice"
    );
}

#[test]
fn pipeline_composer_writes_report_and_summary() {
    let dir = temp_dir();
    let stages = [
        CompositeStage {
            key: "kpu",
            config_json: "{}".to_string(),
            snapshot: Some(Box::new(kpu_snapshot())),
        },
        CompositeStage {
            key: "ai2d",
            config_json: "{}".to_string(),
            snapshot: Some(Box::new(ai2d_snapshot())),
        },
    ];
    let summary = PipelineComposer
        .write_report(&CompositeReportRequest {
            dir: &dir,
            label: "pipeline-full",
            profile_name: "k230",
            frames: 1,
            stages: &stages,
        })
        .expect("pipeline report");
    assert!(summary.contains("model=performance"));
    assert!(summary.contains("frames=1"));
    assert!(summary.contains("ai2d_jobs=15"));
    assert!(summary.contains("kpu_jobs=31"));
    assert!(dir.join("k230-pipeline-perf.json").is_file());
    assert!(dir.join("k230-pipeline-perf.md").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pipeline_composer_reports_missing_performance_stage() {
    let dir = temp_dir();
    let stages = [CompositeStage {
        key: "kpu",
        config_json: "{}".to_string(),
        snapshot: Some(Box::new(kpu_snapshot())),
    }];
    let error = PipelineComposer
        .write_report(&CompositeReportRequest {
            dir: &dir,
            label: "pipeline-full",
            profile_name: "k230",
            frames: 1,
            stages: &stages,
        })
        .expect_err("missing AI2D stage accepted");
    assert_eq!(
        error,
        "--pipeline-perf-report requires both performance devices (kpu=performance, ai2d=functional/missing)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
