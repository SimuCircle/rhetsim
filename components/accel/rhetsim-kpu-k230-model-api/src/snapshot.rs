//! Immutable KPU work snapshot shared by profile consumers.

use crate::work_counters::{KpuInstructionCounts, KpuWorkCounters};
use rhetsim_kit::metrics::{sample as sample_metric, MetricSample};

/// Immutable snapshot of the device's accumulated work and job accounting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerfSnapshot {
    pub work: KpuWorkCounters,
    pub jobs: u64,
    pub failed_jobs: u64,
    pub replay_steps: u64,
    pub last_duration_ns: u64,
    pub pending: bool,
}

impl PerfSnapshot {
    /// Rebuild a snapshot from the unified metric contract.
    ///
    /// `pending` is not a metric; callers sample the device directly when they
    /// need it (the report path only runs after the boot drains the queues).
    pub fn from_metric_samples(samples: &[MetricSample]) -> Option<Self> {
        let get = |name: &str| sample_metric(samples, name).unwrap_or(0);
        Some(Self {
            work: KpuWorkCounters {
                jobs: sample_metric(samples, "jobs")?,
                instructions: get("instructions"),
                instruction_classes: KpuInstructionCounts {
                    scalar: get("scalar_steps"),
                    control: get("control_steps"),
                    l2: get("l2_steps"),
                    conv: get("conv_steps"),
                    mfu: get("mfu_steps"),
                    pdp: get("pdp_steps"),
                },
                macs: get("macs"),
                mfu_elements: get("mfu_elements"),
                pdp_elements: get("pdp_elements"),
                act0_elements: get("act0_elements"),
                l2_read_bytes: get("l2_read_bytes"),
                l2_write_bytes: get("l2_write_bytes"),
                ddr_read_bytes: get("ddr_read_bytes"),
                ddr_write_bytes: get("ddr_write_bytes"),
                fetch_bytes: get("fetch_bytes"),
            },
            jobs: sample_metric(samples, "jobs")?,
            failed_jobs: get("failed_jobs"),
            replay_steps: get("kpu_steps"),
            last_duration_ns: get("last_duration_ns"),
            pending: false,
        })
    }
}
