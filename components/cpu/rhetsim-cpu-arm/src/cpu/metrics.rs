//! Metrics contract for the AArch64 CPU component.

use rhetsim_kit::metrics::{MetricDesc, MetricKind, MetricUnit};

/// Stable metric declarations exposed by the AArch64 CPU.
pub const ARM_CPU_METRICS: &[MetricDesc] = &[
    MetricDesc {
        name: "instructions",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "retired guest instructions",
    },
    MetricDesc {
        name: "jit_blocks_compiled",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "translation blocks compiled by the JIT",
    },
    MetricDesc {
        name: "jit_blocks_executed",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "translated block executions",
    },
    MetricDesc {
        name: "jit_invalidations",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "translation blocks invalidated by the JIT",
    },
    MetricDesc {
        name: "jit_fallbacks",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "instructions executed through the interpreter fallback",
    },
    MetricDesc {
        name: "tlb_invalidations",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "TLB invalidation instructions executed",
    },
    MetricDesc {
        name: "exceptions",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "synchronous exceptions taken",
    },
    MetricDesc {
        name: "interrupts",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "IRQ exceptions delivered",
    },
];
