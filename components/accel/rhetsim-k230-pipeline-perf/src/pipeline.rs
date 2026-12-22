//! Deterministic K230 end-to-end AI2D -> KPU pipeline performance report.
//!
//! The individual stage reports describe the two pure-performance devices in
//! isolation. This report composes them for the official AI pipeline (AI2D
//! preprocessing, then the KPU model), over one or more frames:
//!
//! - `stages.*.timing` aggregates the work of the whole run;
//! - `stages.*.per_frame.timing` divides that work by the frame count and
//!   accounts it separately, so the per-frame numbers are frame-count
//!   invariant and equal the single-frame model;
//! - `pipeline` is one frame's serialized latency;
//! - `steady_state` gives the serialized and ideal cross-frame overlap bounds
//!   with integer milli-FPS.
//!
//! All fields are integers, booleans or ASCII strings; there are no
//! timestamps or absolute paths. The digest is FNV-1a64 over the compact
//! canonical JSON (sorted keys, `,`/`:` separators) with the `digest` field
//! omitted, matching the existing K230 performance reports.

use rhetsim_ai2d_k230_model_api::timing::{Ai2dTiming, Ai2dTimingBreakdown};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kpu_k230_model_api::timing::{KpuTiming, KpuTimingBreakdown};
use rhetsim_kpu_k230_model_api::work_counters::KpuInstructionCounts;
use std::path::Path;

/// Report inputs captured at the end of a dual-performance boot.
pub struct Inputs<'a> {
    pub label: &'a str,
    /// Inferences (frames) completed in this boot.
    pub frames: u64,
    pub kpu_config: &'a serde_json::Value,
    pub ai2d_config: &'a serde_json::Value,
    pub kpu: &'a rhetsim_kpu_k230_model_api::snapshot::PerfSnapshot,
    pub ai2d: &'a rhetsim_ai2d_k230_model_api::PerfSnapshot,
}

/// Values written to the report; the CLI logs the same numbers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub frames: u64,
    pub ai2d_jobs: u64,
    pub kpu_jobs: u64,
    pub ai2d_failed_jobs: u64,
    pub kpu_failed_jobs: u64,
    pub ai2d_pending: bool,
    pub kpu_pending: bool,
    pub balanced_ai2d_ns: u64,
    pub balanced_kpu_ns: u64,
    pub balanced_ns: u64,
    pub balanced_fps_milli: u64,
    pub balanced_overlapped_ns: u64,
    pub balanced_overlapped_fps_milli: u64,
    pub accurate_ai2d_ns: u64,
    pub accurate_kpu_ns: u64,
    pub accurate_ns: u64,
    pub accurate_fps_milli: u64,
    pub accurate_overlapped_ns: u64,
    pub accurate_overlapped_fps_milli: u64,
}

/// Write `k230-pipeline-perf.json` / `.md` and return the values written.
pub fn write_report(dir: &Path, inputs: &Inputs<'_>) -> std::io::Result<Summary> {
    let invalid = |error: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, error);
    let json = build_json(inputs).map_err(invalid)?;
    let markdown = build_markdown(inputs).map_err(invalid)?;
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("k230-pipeline-perf.json"), json)?;
    std::fs::write(dir.join("k230-pipeline-perf.md"), markdown)?;
    summarize(inputs).map_err(invalid)
}

/// Build the deterministic JSON report (including the digest).
pub fn build_json(inputs: &Inputs<'_>) -> Result<String, String> {
    Ok(Report::try_new(inputs)?.build_json())
}

/// Build the human-readable Markdown report.
pub fn build_markdown(inputs: &Inputs<'_>) -> Result<String, String> {
    Ok(Report::try_new(inputs)?.build_markdown())
}

/// The report's numeric summary (used for the boot log).
pub fn summarize(inputs: &Inputs<'_>) -> Result<Summary, String> {
    Ok(Report::try_new(inputs)?.summary())
}

/// FNV-1a 64-bit digest.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn digest_of(payload: &serde_json::Value) -> u64 {
    let canonical = serde_json::to_string(payload).expect("serialize canonical pipeline payload");
    fnv1a64(canonical.as_bytes())
}

fn kpu_timing(level: FidelityLevel, config: &serde_json::Value) -> KpuTiming {
    KpuTiming::for_fidelity(level)
        .expect("timed fidelity level")
        .with_config(config)
}

fn ai2d_timing(level: FidelityLevel, config: &serde_json::Value) -> Ai2dTiming {
    Ai2dTiming::for_fidelity(level)
        .expect("timed fidelity level")
        .with_config(config)
}

/// Integer milli-FPS from a latency, matching `KpuTiming::calibrate`.
fn fps_milli(duration_ns: u64) -> u64 {
    1_000_000_000_000u64 / duration_ns.max(1)
}

fn divide_exact(value: u64, frames: u64, field: &str) -> Result<u64, String> {
    if frames == 0 {
        return Err("frames must be positive".to_string());
    }
    if !value.is_multiple_of(frames) {
        return Err(format!(
            "{field} ({value}) is not divisible by frames ({frames})"
        ));
    }
    Ok(value / frames)
}

fn divide_ai2d_work(
    work: &rhetsim_ai2d_k230_model_api::Ai2dWorkCounters,
    frames: u64,
) -> Result<rhetsim_ai2d_k230_model_api::Ai2dWorkCounters, String> {
    Ok(rhetsim_ai2d_k230_model_api::Ai2dWorkCounters {
        jobs: divide_exact(work.jobs, frames, "ai2d.jobs")?,
        output_pixels: divide_exact(work.output_pixels, frames, "ai2d.output_pixels")?,
        pad_pixels: divide_exact(work.pad_pixels, frames, "ai2d.pad_pixels")?,
        taps: divide_exact(work.taps, frames, "ai2d.taps")?,
        src_bytes: divide_exact(work.src_bytes, frames, "ai2d.src_bytes")?,
        dst_bytes: divide_exact(work.dst_bytes, frames, "ai2d.dst_bytes")?,
        dma_reads: divide_exact(work.dma_reads, frames, "ai2d.dma_reads")?,
        dma_writes: divide_exact(work.dma_writes, frames, "ai2d.dma_writes")?,
    })
}

fn divide_kpu_work(
    work: &rhetsim_kpu_k230_model_api::work_counters::KpuWorkCounters,
    frames: u64,
) -> Result<rhetsim_kpu_k230_model_api::work_counters::KpuWorkCounters, String> {
    let classes = &work.instruction_classes;
    Ok(rhetsim_kpu_k230_model_api::work_counters::KpuWorkCounters {
        jobs: divide_exact(work.jobs, frames, "kpu.jobs")?,
        instructions: divide_exact(work.instructions, frames, "kpu.instructions")?,
        instruction_classes: KpuInstructionCounts {
            scalar: divide_exact(classes.scalar, frames, "kpu.scalar")?,
            control: divide_exact(classes.control, frames, "kpu.control")?,
            l2: divide_exact(classes.l2, frames, "kpu.l2")?,
            conv: divide_exact(classes.conv, frames, "kpu.conv")?,
            mfu: divide_exact(classes.mfu, frames, "kpu.mfu")?,
            pdp: divide_exact(classes.pdp, frames, "kpu.pdp")?,
        },
        macs: divide_exact(work.macs, frames, "kpu.macs")?,
        mfu_elements: divide_exact(work.mfu_elements, frames, "kpu.mfu_elements")?,
        pdp_elements: divide_exact(work.pdp_elements, frames, "kpu.pdp_elements")?,
        act0_elements: divide_exact(work.act0_elements, frames, "kpu.act0_elements")?,
        l2_read_bytes: divide_exact(work.l2_read_bytes, frames, "kpu.l2_read_bytes")?,
        l2_write_bytes: divide_exact(work.l2_write_bytes, frames, "kpu.l2_write_bytes")?,
        ddr_read_bytes: divide_exact(work.ddr_read_bytes, frames, "kpu.ddr_read_bytes")?,
        ddr_write_bytes: divide_exact(work.ddr_write_bytes, frames, "kpu.ddr_write_bytes")?,
        fetch_bytes: divide_exact(work.fetch_bytes, frames, "kpu.fetch_bytes")?,
    })
}

struct Report<'a> {
    label: &'a str,
    frames: u64,
    ai2d: &'a rhetsim_ai2d_k230_model_api::PerfSnapshot,
    kpu: &'a rhetsim_kpu_k230_model_api::snapshot::PerfSnapshot,
    ai2d_pf_work: rhetsim_ai2d_k230_model_api::Ai2dWorkCounters,
    kpu_pf_work: rhetsim_kpu_k230_model_api::work_counters::KpuWorkCounters,
    ai2d_balanced: Ai2dTiming,
    ai2d_accurate: Ai2dTiming,
    kpu_balanced: KpuTiming,
    kpu_accurate: KpuTiming,
    ai2d_balanced_bd: Ai2dTimingBreakdown,
    ai2d_accurate_bd: Ai2dTimingBreakdown,
    kpu_balanced_bd: KpuTimingBreakdown,
    kpu_accurate_bd: KpuTimingBreakdown,
    ai2d_pf_balanced_bd: Ai2dTimingBreakdown,
    ai2d_pf_accurate_bd: Ai2dTimingBreakdown,
    kpu_pf_balanced_bd: KpuTimingBreakdown,
    kpu_pf_accurate_bd: KpuTimingBreakdown,
}

impl<'a> Report<'a> {
    fn try_new(inputs: &Inputs<'a>) -> Result<Self, String> {
        if inputs.frames == 0 {
            return Err("frames must be positive".to_string());
        }
        let ai2d_pf_work = divide_ai2d_work(&inputs.ai2d.work, inputs.frames)?;
        let kpu_pf_work = divide_kpu_work(&inputs.kpu.work, inputs.frames)?;
        let ai2d_balanced = ai2d_timing(FidelityLevel::Loose, inputs.ai2d_config);
        let ai2d_accurate = ai2d_timing(FidelityLevel::Approximate, inputs.ai2d_config);
        let kpu_balanced = kpu_timing(FidelityLevel::Loose, inputs.kpu_config);
        let kpu_accurate = kpu_timing(FidelityLevel::Approximate, inputs.kpu_config);
        Ok(Self {
            label: inputs.label,
            frames: inputs.frames,
            ai2d: inputs.ai2d,
            kpu: inputs.kpu,
            ai2d_pf_work,
            kpu_pf_work,
            ai2d_balanced_bd: ai2d_balanced.account(&inputs.ai2d.work),
            ai2d_accurate_bd: ai2d_accurate.account(&inputs.ai2d.work),
            kpu_balanced_bd: kpu_balanced.account(&inputs.kpu.work),
            kpu_accurate_bd: kpu_accurate.account(&inputs.kpu.work),
            ai2d_pf_balanced_bd: ai2d_balanced.account(&ai2d_pf_work),
            ai2d_pf_accurate_bd: ai2d_accurate.account(&ai2d_pf_work),
            kpu_pf_balanced_bd: kpu_balanced.account(&kpu_pf_work),
            kpu_pf_accurate_bd: kpu_accurate.account(&kpu_pf_work),
            ai2d_balanced,
            ai2d_accurate,
            kpu_balanced,
            kpu_accurate,
        })
    }

    fn pipeline_ns(&self, ai2d_ns: u64, kpu_ns: u64) -> u64 {
        ai2d_ns.saturating_add(kpu_ns)
    }

    fn summary(&self) -> Summary {
        let balanced_ai2d = self.ai2d_pf_balanced_bd.duration_ns;
        let balanced_kpu = self.kpu_pf_balanced_bd.duration_ns;
        let balanced_ns = self.pipeline_ns(balanced_ai2d, balanced_kpu);
        let balanced_overlapped = balanced_ai2d.max(balanced_kpu);
        let accurate_ai2d = self.ai2d_pf_accurate_bd.duration_ns;
        let accurate_kpu = self.kpu_pf_accurate_bd.duration_ns;
        let accurate_ns = self.pipeline_ns(accurate_ai2d, accurate_kpu);
        let accurate_overlapped = accurate_ai2d.max(accurate_kpu);
        Summary {
            frames: self.frames,
            ai2d_jobs: self.ai2d.jobs,
            kpu_jobs: self.kpu.jobs,
            ai2d_failed_jobs: self.ai2d.failed_jobs,
            kpu_failed_jobs: self.kpu.failed_jobs,
            ai2d_pending: self.ai2d.pending,
            kpu_pending: self.kpu.pending,
            balanced_ai2d_ns: balanced_ai2d,
            balanced_kpu_ns: balanced_kpu,
            balanced_ns,
            balanced_fps_milli: fps_milli(balanced_ns),
            balanced_overlapped_ns: balanced_overlapped,
            balanced_overlapped_fps_milli: fps_milli(balanced_overlapped),
            accurate_ai2d_ns: accurate_ai2d,
            accurate_kpu_ns: accurate_kpu,
            accurate_ns,
            accurate_fps_milli: fps_milli(accurate_ns),
            accurate_overlapped_ns: accurate_overlapped,
            accurate_overlapped_fps_milli: fps_milli(accurate_overlapped),
        }
    }

    fn payload(&self) -> serde_json::Value {
        serde_json::json!({
            "report": "rhetsim-k230-pipeline-perf",
            "schema": 2,
            "label": self.label,
            "workload": self.label,
            "frames": self.frames,
            "levels": ["fast", "balanced", "accurate"],
            "stage_order": ["ai2d", "kpu"],
            "assumptions": [
                "Stage timing rows aggregate the whole run; per-frame rows divide the aggregate work counters by frames and account them separately.",
                "pipeline.* is one frame's serialized AI2D then KPU latency; steady_state.serialized repeats it.",
                "steady_state.overlapped is the ideal cross-frame overlap bound (max per-frame stage) assuming double buffering and no shared-bandwidth contention.",
                "fps_milli is thousandths of frames per second: floor(1_000_000_000_000 / max(duration_ns, 1)).",
                "Aggregate durations are not frames * per-frame durations: ceil terms and the KPU queue-depth stall apply to the aggregate work.",
                "Only a boot with both pure-performance devices produces this report; fast has no functional timing and is null.",
            ],
            "models": {
                "ai2d": {
                    "fast": serde_json::Value::Null,
                    "balanced": ai2d_params_json(&self.ai2d_balanced),
                    "accurate": ai2d_params_json(&self.ai2d_accurate),
                },
                "kpu": {
                    "fast": serde_json::Value::Null,
                    "balanced": kpu_params_json(&self.kpu_balanced),
                    "accurate": kpu_params_json(&self.kpu_accurate),
                },
            },
            "stages": {
                "ai2d": self.ai2d_stage_json(),
                "kpu": self.kpu_stage_json(),
            },
            "pipeline": {
                "fast": serde_json::Value::Null,
                "balanced": pipeline_row_json(self.ai2d_pf_balanced_bd.duration_ns, self.kpu_pf_balanced_bd.duration_ns),
                "accurate": pipeline_row_json(self.ai2d_pf_accurate_bd.duration_ns, self.kpu_pf_accurate_bd.duration_ns),
            },
            "steady_state": {
                "fast": serde_json::Value::Null,
                "balanced": steady_state_row_json(self.ai2d_pf_balanced_bd.duration_ns, self.kpu_pf_balanced_bd.duration_ns),
                "accurate": steady_state_row_json(self.ai2d_pf_accurate_bd.duration_ns, self.kpu_pf_accurate_bd.duration_ns),
            },
            "verification": {
                "source": "performance",
                "stages": {
                    "ai2d": {
                        "jobs": self.ai2d.jobs,
                        "failed_jobs": self.ai2d.failed_jobs,
                        "pending": self.ai2d.pending,
                    },
                    "kpu": {
                        "jobs": self.kpu.jobs,
                        "failed_jobs": self.kpu.failed_jobs,
                        "pending": self.kpu.pending,
                    },
                },
            },
        })
    }

    fn ai2d_stage_json(&self) -> serde_json::Value {
        serde_json::json!({
            "jobs": self.ai2d.jobs,
            "failed_jobs": self.ai2d.failed_jobs,
            "timing": {
                "fast": serde_json::Value::Null,
                "balanced": ai2d_breakdown_json(&self.ai2d_balanced_bd),
                "accurate": ai2d_breakdown_json(&self.ai2d_accurate_bd),
            },
            "per_frame": {
                "jobs": self.ai2d_pf_work.jobs,
                "timing": {
                    "fast": serde_json::Value::Null,
                    "balanced": ai2d_breakdown_json(&self.ai2d_pf_balanced_bd),
                    "accurate": ai2d_breakdown_json(&self.ai2d_pf_accurate_bd),
                },
            },
        })
    }

    fn kpu_stage_json(&self) -> serde_json::Value {
        serde_json::json!({
            "jobs": self.kpu.jobs,
            "failed_jobs": self.kpu.failed_jobs,
            "timing": {
                "fast": serde_json::Value::Null,
                "balanced": kpu_breakdown_json(&self.kpu_balanced_bd),
                "accurate": kpu_breakdown_json(&self.kpu_accurate_bd),
            },
            "per_frame": {
                "jobs": self.kpu_pf_work.jobs,
                "timing": {
                    "fast": serde_json::Value::Null,
                    "balanced": kpu_breakdown_json(&self.kpu_pf_balanced_bd),
                    "accurate": kpu_breakdown_json(&self.kpu_pf_accurate_bd),
                },
            },
        })
    }

    fn build_json(&self) -> String {
        let mut payload = self.payload();
        let digest = digest_of(&payload);
        payload
            .as_object_mut()
            .expect("report payload is an object")
            .insert(
                "digest".to_string(),
                serde_json::Value::String(format!("fnv1a64:{digest:016x}")),
            );
        serde_json::to_string_pretty(&payload).expect("serialize k230 pipeline perf report")
    }

    fn build_markdown(&self) -> String {
        let digest = digest_of(&self.payload());
        let summary = self.summary();
        format!(
            "# RhetSim K230 AI2D -> KPU pipeline performance report\n\
             \n\
             - label: `{}`\n\
             - source: `performance`\n\
             - frames: {}\n\
             - stage order: `ai2d -> kpu`\n\
             - AI2D jobs: {} aggregate / {} per frame (failed {}, pending {})\n\
             - KPU jobs: {} aggregate / {} per frame (failed {}, pending {})\n\
             - digest: `fnv1a64:{digest:016x}`\n\
             \n\
             ## Per-frame latency (serialized)\n\
             \n\
             | Level | AI2D ns | KPU ns | duration ns | fps_milli |\n\
             |---|---:|---:|---:|---:|\n\
             | balanced | {} | {} | {} | {} |\n\
             | accurate | {} | {} | {} | {} |\n\
             \n\
             ## Steady state\n\
             \n\
             | Level | serialized ns | serialized fps_milli | overlapped ns | overlapped fps_milli | bound |\n\
             |---|---:|---:|---:|---:|---|\n\
             | balanced | {} | {} | {} | {} | {} |\n\
             | accurate | {} | {} | {} | {} | {} |\n\
             \n\
             ## Aggregate stages\n\
             \n\
             | Stage | jobs | balanced ns | accurate ns |\n\
             |---|---:|---:|---:|\n\
             | AI2D | {} | {} | {} |\n\
             | KPU | {} | {} | {} |\n\
             \n\
             ## Assumptions\n\
             \n\
             - Aggregate timing rows describe the whole run; per-frame rows account the aggregate work divided by the frame count.\n\
             - `steady_state.serialized` is AI2D + KPU; `steady_state.overlapped` is the ideal double-buffered bound (max stage).\n\
             - `fps_milli = 1_000_000_000_000 / max(duration_ns, 1)`.\n",
            self.label,
            self.frames,
            self.ai2d.jobs,
            self.ai2d_pf_work.jobs,
            self.ai2d.failed_jobs,
            self.ai2d.pending,
            self.kpu.jobs,
            self.kpu_pf_work.jobs,
            self.kpu.failed_jobs,
            self.kpu.pending,
            summary.balanced_ai2d_ns,
            summary.balanced_kpu_ns,
            summary.balanced_ns,
            summary.balanced_fps_milli,
            summary.accurate_ai2d_ns,
            summary.accurate_kpu_ns,
            summary.accurate_ns,
            summary.accurate_fps_milli,
            summary.balanced_ns,
            summary.balanced_fps_milli,
            summary.balanced_overlapped_ns,
            summary.balanced_overlapped_fps_milli,
            bound(&summary, true),
            summary.accurate_ns,
            summary.accurate_fps_milli,
            summary.accurate_overlapped_ns,
            summary.accurate_overlapped_fps_milli,
            bound(&summary, false),
            self.ai2d.jobs,
            self.ai2d_balanced_bd.duration_ns,
            self.ai2d_accurate_bd.duration_ns,
            self.kpu.jobs,
            self.kpu_balanced_bd.duration_ns,
            self.kpu_accurate_bd.duration_ns,
        )
    }
}

fn bound(summary: &Summary, balanced: bool) -> &'static str {
    let (ai2d, kpu) = if balanced {
        (summary.balanced_ai2d_ns, summary.balanced_kpu_ns)
    } else {
        (summary.accurate_ai2d_ns, summary.accurate_kpu_ns)
    };
    if ai2d > kpu {
        "ai2d"
    } else {
        "kpu"
    }
}

fn pipeline_row_json(ai2d_ns: u64, kpu_ns: u64) -> serde_json::Value {
    let duration_ns = ai2d_ns.saturating_add(kpu_ns);
    serde_json::json!({
        "ai2d_ns": ai2d_ns,
        "kpu_ns": kpu_ns,
        "duration_ns": duration_ns,
        "fps_milli": fps_milli(duration_ns),
    })
}

fn steady_state_row_json(ai2d_ns: u64, kpu_ns: u64) -> serde_json::Value {
    let serialized_ns = ai2d_ns.saturating_add(kpu_ns);
    let overlapped_ns = ai2d_ns.max(kpu_ns);
    let bound = if ai2d_ns > kpu_ns { "ai2d" } else { "kpu" };
    serde_json::json!({
        "ai2d_ns": ai2d_ns,
        "kpu_ns": kpu_ns,
        "serialized_ns": serialized_ns,
        "serialized_fps_milli": fps_milli(serialized_ns),
        "overlapped_ns": overlapped_ns,
        "overlapped_fps_milli": fps_milli(overlapped_ns),
        "bound": bound,
    })
}

fn ai2d_params_json(timing: &Ai2dTiming) -> serde_json::Value {
    serde_json::json!({
        "clock_hz": timing.clock_hz,
        "pixels_per_cycle": timing.pixels_per_cycle,
        "sram_bytes_per_ns": timing.sram_bytes_per_ns,
        "ddr_bytes_per_ns": timing.ddr_bytes_per_ns,
        "dma_latency_ns": timing.dma_latency_ns,
        "tile_overhead_ns": timing.tile_overhead_ns,
        "overlap": timing.overlap,
    })
}

fn kpu_params_json(timing: &KpuTiming) -> serde_json::Value {
    serde_json::json!({
        "clock_hz": timing.clock_hz,
        "macs_per_cycle": timing.macs_per_cycle,
        "array_utilization_permille": timing.array_utilization_permille,
        "sram_bytes_per_ns": timing.sram_bytes_per_ns,
        "ddr_bytes_per_ns": timing.ddr_bytes_per_ns,
        "dma_latency_ns": timing.dma_latency_ns,
        "queue_overhead_ns": timing.queue_overhead_ns,
        "queue_depth": timing.queue_depth,
        "overlap": timing.overlap,
    })
}

fn ai2d_breakdown_json(breakdown: &Ai2dTimingBreakdown) -> serde_json::Value {
    serde_json::json!({
        "jobs": breakdown.jobs,
        "output_pixels": breakdown.output_pixels,
        "pad_pixels": breakdown.pad_pixels,
        "taps": breakdown.taps,
        "src_bytes": breakdown.src_bytes,
        "dst_bytes": breakdown.dst_bytes,
        "px_ns": breakdown.px_ns,
        "sram_ns": breakdown.sram_ns,
        "compute_ns": breakdown.compute_ns,
        "transfer_ns": breakdown.transfer_ns,
        "memory_ns": breakdown.memory_ns,
        "core_ns": breakdown.core_ns,
        "overhead_ns": breakdown.overhead_ns,
        "stall_ns": breakdown.stall_ns,
        "duration_ns": breakdown.duration_ns,
    })
}

fn kpu_breakdown_json(breakdown: &KpuTimingBreakdown) -> serde_json::Value {
    serde_json::json!({
        "jobs": breakdown.jobs,
        "ops": breakdown.ops,
        "macs": breakdown.macs,
        "element_ops": breakdown.element_ops,
        "l2_bytes": breakdown.l2_bytes,
        "ddr_bytes": breakdown.ddr_bytes,
        "fetch_bytes": breakdown.fetch_bytes,
        "compute_ns": breakdown.compute_ns,
        "core_ns": breakdown.core_ns,
        "memory_ns": breakdown.memory_ns,
        "overhead_ns": breakdown.overhead_ns,
        "stall_ns": breakdown.stall_ns,
        "duration_ns": breakdown.duration_ns,
    })
}
