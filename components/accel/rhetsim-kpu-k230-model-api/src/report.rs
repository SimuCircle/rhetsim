//! Deterministic K230 KPU L1 performance report (`--k230-perf-report`).
//!
//! The report is generated from the shared trace replay ([`crate::analyze`])
//! for either the functional or the performance KPU model.
//! The three fidelity levels are computed from the same work counters,
//! independently of the fidelity the boot itself used, so one boot yields
//! fast/balanced/accurate.
//!
//! All fields are integers, booleans or ASCII strings; there are no
//! timestamps or absolute paths. The digest is FNV-1a64 over the compact
//! canonical JSON (sorted keys, `,`/`:` separators) with the `digest` field
//! omitted, matching the platform scripts' canonicalization.

use crate::analyze::Analysis;
use crate::timing::{
    CalibrationNetwork, CalibrationResult, KpuTiming, KpuTimingBreakdown, CALIBRATION_NETWORKS,
};
use crate::work_counters::KpuWorkCounters;
use rhetsim_kit::backend::timing::FidelityLevel;
use std::path::Path;

/// Which model produced the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportSource {
    /// Functional KPU with the trace step oracle.
    Functional,
    /// Pure-performance device (no functional output/oracle).
    Performance,
}

impl ReportSource {
    fn name(self) -> &'static str {
        match self {
            ReportSource::Functional => "functional",
            ReportSource::Performance => "performance",
        }
    }
}

/// Report inputs captured at the end of a boot.
pub struct Inputs<'a> {
    pub label: &'a str,
    pub config: &'a serde_json::Value,
    pub analysis: &'a Analysis,
    pub source: ReportSource,
    pub failed_jobs: u64,
}

/// Build the report and write `k230-perf.json` / `k230-perf.md`.
pub fn write_report(dir: &Path, inputs: &Inputs<'_>) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("k230-perf.json"), build_json(inputs))?;
    std::fs::write(dir.join("k230-perf.md"), build_markdown(inputs))?;
    Ok(())
}

/// Build the deterministic JSON report (including the digest).
pub fn build_json(inputs: &Inputs<'_>) -> String {
    let report = Report::new(inputs);
    let mut payload = report.payload();
    let digest = digest_of(&payload);
    payload
        .as_object_mut()
        .expect("report payload is an object")
        .insert(
            "digest".to_string(),
            serde_json::Value::String(format!("fnv1a64:{digest:016x}")),
        );
    serde_json::to_string_pretty(&payload).expect("serialize k230 perf report")
}

/// Build the human-readable Markdown report.
pub fn build_markdown(inputs: &Inputs<'_>) -> String {
    let report = Report::new(inputs);
    let digest = digest_of(&report.payload());
    report.markdown(digest)
}

/// FNV-1a 64-bit digest.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn digest_of(payload: &serde_json::Value) -> u64 {
    let canonical = serde_json::to_string(payload).expect("serialize canonical k230 perf payload");
    fnv1a64(canonical.as_bytes())
}

fn cfg_u64(config: &serde_json::Value, key: &str, default: u64) -> u64 {
    config
        .get(key)
        .and_then(|value| value.as_u64())
        .unwrap_or(default)
}

/// Timing model for `level` with manifest config overrides applied.
fn timing_with_config(level: FidelityLevel, config: &serde_json::Value) -> KpuTiming {
    let mut timing = KpuTiming::for_fidelity(level).expect("timed fidelity level");
    timing.clock_hz = cfg_u64(config, "clock_hz", timing.clock_hz);
    timing.macs_per_cycle =
        cfg_u64(config, "macs_per_cycle", u64::from(timing.macs_per_cycle)) as u32;
    timing.array_utilization_permille = cfg_u64(
        config,
        "array_utilization_permille",
        u64::from(timing.array_utilization_permille),
    ) as u32;
    timing.sram_bytes_per_ns = cfg_u64(config, "sram_bytes_per_ns", timing.sram_bytes_per_ns);
    timing.ddr_bytes_per_ns = cfg_u64(
        config,
        "ddr_bytes_per_ns",
        cfg_u64(config, "bandwidth_gbps", timing.ddr_bytes_per_ns),
    );
    timing.dma_latency_ns = cfg_u64(config, "dma_latency_ns", timing.dma_latency_ns);
    timing.queue_overhead_ns = cfg_u64(config, "queue_overhead_ns", timing.queue_overhead_ns);
    timing.queue_depth = cfg_u64(config, "queue_depth", u64::from(timing.queue_depth)) as u32;
    timing
}

struct CalibrationRow {
    network: &'static CalibrationNetwork,
    balanced: CalibrationResult,
    accurate: CalibrationResult,
}

struct Report<'a> {
    label: &'a str,
    work: KpuWorkCounters,
    analysis: &'a Analysis,
    source: ReportSource,
    failed_jobs: u64,
    balanced: KpuTiming,
    accurate: KpuTiming,
    balanced_breakdown: KpuTimingBreakdown,
    accurate_breakdown: KpuTimingBreakdown,
    calibration: Vec<CalibrationRow>,
}

impl<'a> Report<'a> {
    fn new(inputs: &Inputs<'a>) -> Self {
        let balanced = timing_with_config(FidelityLevel::Loose, inputs.config);
        let accurate = timing_with_config(FidelityLevel::Approximate, inputs.config);
        let balanced_breakdown = balanced.account(&inputs.analysis.work);
        let accurate_breakdown = accurate.account(&inputs.analysis.work);
        let calibration = CALIBRATION_NETWORKS
            .iter()
            .map(|network| CalibrationRow {
                network,
                balanced: balanced.calibrate(network),
                accurate: accurate.calibrate(network),
            })
            .collect();
        Self {
            label: inputs.label,
            work: inputs.analysis.work,
            analysis: inputs.analysis,
            source: inputs.source,
            failed_jobs: inputs.failed_jobs,
            balanced,
            accurate,
            balanced_breakdown,
            accurate_breakdown,
            calibration,
        }
    }

    fn payload(&self) -> serde_json::Value {
        let fast = serde_json::Value::Null;
        let (first_assumption, work_assumption, functional_steps, match_value) = match self.source {
            ReportSource::Functional => (
                "Times are analytical integer nanoseconds; jobs complete synchronously and the simulation clock is not advanced.",
                "Work counters come from an independent count-only trace replay; its instruction count must equal the functional model's step count.",
                serde_json::json!(self.analysis.functional_steps),
                serde_json::json!(self.analysis.functional_steps == self.analysis.replay_steps),
            ),
            ReportSource::Performance => (
                "Jobs complete at the modeled deadline; the boot loop advances CLINT time and raises the KPU level IRQ, and the device does not write functional output tensors.",
                "Work counters come from the performance device's independent count-only replay; the test suite compares its step count with the functional build's kpu_steps.",
                serde_json::Value::Null,
                serde_json::Value::Null,
            ),
        };
        serde_json::json!({
            "report": "rhetsim-k230-perf",
            "schema": 2,
            "label": self.label,
            "workload": self.label,
            "levels": ["fast", "balanced", "accurate"],
            "assumptions": [
                first_assumption,
                work_assumption,
                "ai_clk is assumed 800 MHz (PLL0/PLL3 divided by 2) with 512 INT8 MACs/cycle at an assumed array utilization; defaults are architectural assumptions, not calibrated.",
                "L2 traffic is operation-level tensor/parameter traffic; instruction fetch bytes are excluded from DMA time.",
                "DDR is the CanMV-K230 LPDDR3 2133 Mbps x 32-bit part (8.532 GB/s), modeled as 8 bytes/ns with 100 ns latency.",
                "Datasheet target-comparison MAC counts are multiply-adds per inference; published FLOPs convert at 2 FLOPs/MAC."
            ],
            "verification": {
                "source": self.source.name(),
                "jobs": self.analysis.jobs,
                "functional_steps": functional_steps,
                "replay_steps": self.analysis.replay_steps,
                "match": match_value,
                "failed_jobs": self.failed_jobs,
            },
            "models": {
                "kpu": {
                    "fast": fast,
                    "balanced": timing_json(&self.balanced),
                    "accurate": timing_json(&self.accurate)
                }
            },
            "kpu": {
                "metrics": metrics_json(&self.work),
                "timing": {
                    "fast": serde_json::Value::Null,
                    "balanced": breakdown_json(&self.balanced_breakdown),
                    "accurate": breakdown_json(&self.accurate_breakdown)
                },
                "calibration": calibration_json(&self.calibration)
            },
            "dram": {
                "standard": "LPDDR3",
                "part": "NT6CL128M32DM-H0",
                "bus_width_bits": 32,
                "data_rate_mbps": 2133,
                "peak_bandwidth_mb_s": 8532,
                "model_ddr_bytes_per_ns": self.balanced.ddr_bytes_per_ns,
                "assumed_latency_ns": self.balanced.dma_latency_ns,
                "queue_depth": self.balanced.queue_depth
            }
        })
    }

    fn markdown(&self, digest: u64) -> String {
        let mut out = String::new();
        out.push_str("# K230 KPU L1 performance report\n\n");
        out.push_str(&format!("- Workload label: `{}`\n", self.label));
        out.push_str(&format!("- Digest: `fnv1a64:{digest:016x}`\n"));
        out.push_str(
            "- Levels: fast (functional, no timing), balanced (overlap), accurate (serialized)\n",
        );
        match self.source {
            ReportSource::Functional => out.push_str(&format!(
                "- Independent replay: {} jobs, functional steps {}, replay steps {}, match: {}\n\n",
                self.analysis.jobs,
                self.analysis.functional_steps,
                self.analysis.replay_steps,
                self.analysis.functional_steps == self.analysis.replay_steps
            )),
            ReportSource::Performance => out.push_str(&format!(
                "- Performance device: {} jobs, replay steps {}, failed jobs {}\n\n",
                self.analysis.jobs, self.analysis.replay_steps, self.failed_jobs
            )),
        }
        let first_assumption = match self.source {
            ReportSource::Functional => {
                "Times are analytical integer nanoseconds; jobs complete synchronously and the simulation clock is not advanced."
            }
            ReportSource::Performance => {
                "Jobs complete at the modeled deadline; the boot loop advances CLINT time and raises the KPU level IRQ, and the device does not write functional output tensors."
            }
        };
        let work_assumption = match self.source {
            ReportSource::Functional => {
                "Work counters come from an independent count-only trace replay; its instruction count must equal the functional model's step count."
            }
            ReportSource::Performance => {
                "Work counters come from the performance device's independent count-only replay; the test suite compares its step count with the functional build's kpu_steps."
            }
        };
        out.push_str("## Assumptions\n\n");
        for assumption in [
            first_assumption,
            work_assumption,
            "ai_clk is assumed 800 MHz (PLL0/PLL3 divided by 2); the array width and utilization are architectural assumptions compared against the datasheet FPS targets, not calibrated to silicon.",
            "L2 traffic is operation-level tensor/parameter traffic; instruction fetch bytes are excluded from DMA time.",
            "DDR is the CanMV-K230 LPDDR3 2133 Mbps x 32-bit part (8.532 GB/s), modeled as 8 bytes/ns with 100 ns latency.",
            "Datasheet target-comparison MAC counts are multiply-adds per inference; published FLOPs convert at 2 FLOPs/MAC.",
        ] {
            out.push_str(&format!("- {assumption}\n"));
        }
        out.push_str("\n## KPU parameters\n\n");
        out.push_str("| level | clock_hz | macs/cycle | util (permille) | SRAM B/ns | DDR B/ns | latency ns | overhead ns | depth | overlap |\n");
        out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|:---:|\n");
        for (name, timing) in [("balanced", &self.balanced), ("accurate", &self.accurate)] {
            out.push_str(&format!(
                "| {name} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                timing.clock_hz,
                timing.macs_per_cycle,
                timing.array_utilization_permille,
                timing.sram_bytes_per_ns,
                timing.ddr_bytes_per_ns,
                timing.dma_latency_ns,
                timing.queue_overhead_ns,
                timing.queue_depth,
                timing.overlap
            ));
        }
        out.push_str("\n## Measured KPU work\n\n");
        out.push_str("| counter | value |\n|---|---:|\n");
        for (name, value) in [
            ("jobs", self.work.jobs),
            ("instructions", self.work.instructions),
            ("scalar", self.work.instruction_classes.scalar),
            ("control", self.work.instruction_classes.control),
            ("l2", self.work.instruction_classes.l2),
            ("conv", self.work.instruction_classes.conv),
            ("mfu", self.work.instruction_classes.mfu),
            ("pdp", self.work.instruction_classes.pdp),
            ("macs", self.work.macs),
            ("element_ops", self.work.element_ops()),
            ("l2_read_bytes", self.work.l2_read_bytes),
            ("l2_write_bytes", self.work.l2_write_bytes),
            ("ddr_read_bytes", self.work.ddr_read_bytes),
            ("ddr_write_bytes", self.work.ddr_write_bytes),
            ("fetch_bytes", self.work.fetch_bytes),
        ] {
            out.push_str(&format!("| {name} | {value} |\n"));
        }
        out.push_str("\n## KPU timing\n\n");
        out.push_str("| level | jobs | ops | l2 bytes | ddr bytes | compute ns | memory ns | core ns | overhead ns | stall ns | duration ns |\n");
        out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        for (name, b) in [
            ("fast", None),
            ("balanced", Some(&self.balanced_breakdown)),
            ("accurate", Some(&self.accurate_breakdown)),
        ] {
            match b {
                None => out.push_str(&format!(
                    "| {name} | - | - | - | - | - | - | - | - | - | - |\n"
                )),
                Some(b) => out.push_str(&format!(
                    "| {name} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    b.jobs,
                    b.ops,
                    b.l2_bytes,
                    b.ddr_bytes,
                    b.compute_ns,
                    b.memory_ns,
                    b.core_ns,
                    b.overhead_ns,
                    b.stall_ns,
                    b.duration_ns
                )),
            }
        }
        out.push_str("\n## Datasheet target comparison (MAC-issue only, batch 1)\n\n");
        out.push_str("| network | MACs | target fps | implied GMAC/s | balanced fps | error permille | accurate fps | error permille |\n");
        out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|\n");
        for row in &self.calibration {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                row.network.name,
                row.network.macs,
                row.network.target_fps,
                row.balanced.implied_gmac_s,
                row.balanced.modeled_fps_milli,
                row.balanced.error_permille,
                row.accurate.modeled_fps_milli,
                row.accurate.error_permille
            ));
        }
        out.push_str("\nFPS columns are thousandths of a frame per second. The datasheet targets are mutually inconsistent for a single sustained throughput; per-network error is reported as-is. These rows compare analytical assumptions against published targets; they are not a silicon calibration. The TRM cross-check figures are ResNet50 70 fps and MobileNetV2 560 fps.\n\n");
        out.push_str("## DRAM\n\n");
        out.push_str("| field | value |\n|---|---|\n");
        out.push_str(&format!(
            "| standard | LPDDR3 |\n| part | NT6CL128M32DM-H0 |\n| bus width (bits) | 32 |\n| data rate (Mbps) | 2133 |\n| peak bandwidth (MB/s) | 8532 |\n| modeled DDR (B/ns) | {} |\n| assumed latency (ns) | {} |\n| queue depth | {} |\n",
            self.balanced.ddr_bytes_per_ns, self.balanced.dma_latency_ns, self.balanced.queue_depth
        ));
        out.push_str("\n## Reproduction\n\n");
        out.push_str("```bash\n./run.sh test k230-ai --instance canmv-k230\n");
        out.push_str("python3 scripts/tests/k230-perf-check.py <report>/k230-perf.json\n```\n");
        out
    }
}

fn timing_json(timing: &KpuTiming) -> serde_json::Value {
    serde_json::json!({
        "clock_hz": timing.clock_hz,
        "macs_per_cycle": timing.macs_per_cycle,
        "array_utilization_permille": timing.array_utilization_permille,
        "sram_bytes_per_ns": timing.sram_bytes_per_ns,
        "ddr_bytes_per_ns": timing.ddr_bytes_per_ns,
        "dma_latency_ns": timing.dma_latency_ns,
        "queue_overhead_ns": timing.queue_overhead_ns,
        "queue_depth": timing.queue_depth,
        "overlap": timing.overlap
    })
}

fn metrics_json(work: &KpuWorkCounters) -> serde_json::Value {
    serde_json::json!({
        "jobs": work.jobs,
        "instructions": work.instructions,
        "instruction_classes": {
            "scalar": work.instruction_classes.scalar,
            "control": work.instruction_classes.control,
            "l2": work.instruction_classes.l2,
            "conv": work.instruction_classes.conv,
            "mfu": work.instruction_classes.mfu,
            "pdp": work.instruction_classes.pdp
        },
        "macs": work.macs,
        "mfu_elements": work.mfu_elements,
        "pdp_elements": work.pdp_elements,
        "act0_elements": work.act0_elements,
        "l2_read_bytes": work.l2_read_bytes,
        "l2_write_bytes": work.l2_write_bytes,
        "l2_bytes": work.l2_bytes(),
        "ddr_read_bytes": work.ddr_read_bytes,
        "ddr_write_bytes": work.ddr_write_bytes,
        "ddr_bytes": work.ddr_bytes(),
        "fetch_bytes": work.fetch_bytes
    })
}

fn breakdown_json(breakdown: &KpuTimingBreakdown) -> serde_json::Value {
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
        "duration_ns": breakdown.duration_ns
    })
}

fn calibration_json(rows: &[CalibrationRow]) -> serde_json::Value {
    let networks: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            serde_json::json!({
                "network": row.network.name,
                "macs": row.network.macs,
                "target_fps": row.network.target_fps,
                "implied_gmac_s": row.balanced.implied_gmac_s,
                "levels": {
                    "balanced": {
                        "duration_ns": row.balanced.duration_ns,
                        "modeled_fps_milli": row.balanced.modeled_fps_milli,
                        "error_permille": row.balanced.error_permille
                    },
                    "accurate": {
                        "duration_ns": row.accurate.duration_ns,
                        "modeled_fps_milli": row.accurate.modeled_fps_milli,
                        "error_permille": row.accurate.error_permille
                    }
                }
            })
        })
        .collect();
    serde_json::json!({
        "convention": "MAC counts are multiply-adds per inference; published FLOPs convert at 2 FLOPs/MAC.",
        "targets_source": "K230 KPU datasheet INT8 acceptance targets (spike section 8)",
        "trm_claim_fps": {"resnet50": 70, "mobilenetv2": 560},
        "networks": networks
    })
}
