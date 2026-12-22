//! Immutable AI2D work snapshot shared by profile consumers.

use crate::work_counters::Ai2dWorkCounters;
use rhetsim_kit::metrics::{sample as sample_metric, MetricSample};

/// Immutable snapshot of the device's accumulated work and job accounting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerfSnapshot {
    pub work: Ai2dWorkCounters,
    pub jobs: u64,
    pub failed_jobs: u64,
    pub last_duration_ns: u64,
    pub pending: bool,
}

impl PerfSnapshot {
    /// Rebuild a snapshot from the unified metric contract.
    pub fn from_metric_samples(samples: &[MetricSample]) -> Option<Self> {
        let get = |name: &str| sample_metric(samples, name).unwrap_or(0);
        Some(Self {
            work: Ai2dWorkCounters {
                jobs: sample_metric(samples, "jobs")?,
                output_pixels: get("output_pixels"),
                pad_pixels: get("pad_pixels"),
                taps: get("taps"),
                src_bytes: get("src_bytes"),
                dst_bytes: get("dst_bytes"),
                dma_reads: get("dma_reads"),
                dma_writes: get("dma_writes"),
            },
            jobs: sample_metric(samples, "jobs")?,
            failed_jobs: get("failed_jobs"),
            last_duration_ns: get("last_duration_ns"),
            pending: false,
        })
    }
}
