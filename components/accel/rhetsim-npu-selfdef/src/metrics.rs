//! NPU metric contract, counters, and descriptor work accounting.

use crate::desc::{opcode, Descriptor};
use crate::timing::TimingBreakdown;
use rhetsim_kit::{MetricDesc, MetricKind, MetricUnit};

/// Metric contract exposed by every NPU model.
pub const NPU_METRICS: &[MetricDesc] = &[
    MetricDesc {
        name: "descriptors",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "processed descriptors",
    },
    MetricDesc {
        name: "total_macs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "MAC operations performed",
    },
    MetricDesc {
        name: "total_bytes",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: true,
        description: "bytes moved by DMA",
    },
    MetricDesc {
        name: "total_compute_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Counter,
        invariant: false,
        description: "modeled compute time",
    },
    MetricDesc {
        name: "total_memory_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Counter,
        invariant: false,
        description: "modeled memory time",
    },
    MetricDesc {
        name: "total_duration_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Counter,
        invariant: false,
        description: "modeled operation duration",
    },
];

/// Counters reported by the NPU performance model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NpuMetrics {
    /// Last operation breakdown.
    pub last: TimingBreakdown,
    /// Cumulative compute time.
    pub total_compute_ns: u64,
    /// Cumulative memory time.
    pub total_memory_ns: u64,
    /// Cumulative modeled duration.
    pub total_duration_ns: u64,
    /// Cumulative MAC operations.
    pub total_macs: u64,
    /// Cumulative bytes moved.
    pub total_bytes: u64,
    /// Processed descriptors.
    pub descriptors: u64,
}

/// Work performed by one successfully completed compute descriptor.
pub(super) fn descriptor_work(descriptor: &Descriptor) -> Option<(u64, u64)> {
    match descriptor.opcode {
        opcode::GEMM_INT8 => {
            let m = u64::from(descriptor.m);
            let n = u64::from(descriptor.n);
            let k = u64::from(descriptor.k);
            let macs = m.saturating_mul(n).saturating_mul(k);
            let bytes = m
                .saturating_mul(k)
                .saturating_add(k.saturating_mul(n))
                .saturating_add(m.saturating_mul(n).saturating_mul(4));
            Some((macs, bytes))
        }
        opcode::SOFTMAX => {
            let n = u64::from(descriptor.n);
            Some((n.saturating_mul(5), n.saturating_mul(8)))
        }
        _ => None,
    }
}
