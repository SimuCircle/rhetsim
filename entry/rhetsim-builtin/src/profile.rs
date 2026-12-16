//! Built-in profile-level report composers.
//!
//! A composer combines the detached snapshots of several component profile
//! hooks into a deterministic profile report. The component hook contract
//! lives in `rhetsim-core::profile`; this crate owns the built-in K230
//! AI2D -> KPU pipeline composition because it links both performance models.

use rhetsim_core::profile::{CompositeReportRequest, ProfileComposer};
use std::any::Any;
use std::path::Path;

/// Composes the K230 AI2D -> KPU pipeline report.
pub struct PipelineComposer;

fn downcast<T: 'static>(value: Option<&Box<dyn Any + Send + Sync>>) -> Option<&T> {
    value.and_then(|value| value.downcast_ref::<T>())
}

fn parse_config(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or(serde_json::Value::Null)
}

impl ProfileComposer for PipelineComposer {
    fn profile_key(&self) -> &'static str {
        "pipeline"
    }

    fn write_report(&self, request: &CompositeReportRequest<'_>) -> Result<String, String> {
        let mut kpu = None;
        let mut ai2d = None;
        let mut kpu_config = "null".to_string();
        let mut ai2d_config = "null".to_string();
        for stage in request.stages {
            match stage.key {
                "kpu" => {
                    kpu = downcast::<rhetsim_perf_kpu::PerfSnapshot>(stage.snapshot.as_ref());
                    kpu_config = stage.config_json.clone();
                }
                "ai2d" => {
                    ai2d = downcast::<rhetsim_perf_ai2d::PerfSnapshot>(stage.snapshot.as_ref());
                    ai2d_config = stage.config_json.clone();
                }
                _ => {}
            }
        }
        let (Some(kpu), Some(ai2d)) = (kpu, ai2d) else {
            return Err(format!(
                "--pipeline-perf-report requires both performance devices (kpu={}, ai2d={})",
                if kpu.is_some() {
                    "performance"
                } else {
                    "functional/missing"
                },
                if ai2d.is_some() {
                    "performance"
                } else {
                    "functional/missing"
                }
            ));
        };
        let kpu_config = parse_config(&kpu_config);
        let ai2d_config = parse_config(&ai2d_config);
        let inputs = crate::pipeline::Inputs {
            label: request.label,
            frames: request.frames,
            kpu_config: &kpu_config,
            ai2d_config: &ai2d_config,
            kpu,
            ai2d,
        };
        let summary =
            crate::pipeline::write_report(Path::new(request.dir), &inputs).map_err(|error| {
                format!(
                    "{}: failed to write the pipeline perf report: {error}",
                    request.profile_name
                )
            })?;
        Ok(format!(
            "model=performance frames={} ai2d_jobs={} kpu_jobs={} balanced_ns={} accurate_ns={} \
             balanced_fps_milli={} accurate_fps_milli={} balanced_overlapped_ns={} \
             accurate_overlapped_ns={}",
            summary.frames,
            summary.ai2d_jobs,
            summary.kpu_jobs,
            summary.balanced_ns,
            summary.accurate_ns,
            summary.balanced_fps_milli,
            summary.accurate_fps_milli,
            summary.balanced_overlapped_ns,
            summary.accurate_overlapped_ns
        ))
    }
}

/// Profile-level report composers contributed by the built-in components.
pub fn profile_composers() -> Vec<&'static dyn ProfileComposer> {
    vec![&PipelineComposer]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::profile::CompositeStage;
    use rhetsim_perf_ai2d::Ai2dWork;
    use rhetsim_perf_kpu::KpuInstructionCounts;
    use rhetsim_perf_kpu::KpuWork;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> std::path::PathBuf {
        let index = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "rhetsim-builtin-profile-{}-{index}",
            std::process::id()
        ))
    }

    fn kpu_snapshot() -> rhetsim_perf_kpu::PerfSnapshot {
        rhetsim_perf_kpu::PerfSnapshot {
            work: KpuWork {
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

    fn ai2d_snapshot() -> rhetsim_perf_ai2d::PerfSnapshot {
        rhetsim_perf_ai2d::PerfSnapshot {
            work: Ai2dWork {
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
}
