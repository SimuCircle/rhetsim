//! Metrics contract for the RISC-V CPU component.

use crate::machine::state::RiscvCpu;
use rhetsim_kit::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};

/// Stable metric declarations exposed by the RISC-V CPU.
pub const RISCV_CPU_METRICS: &[MetricDesc] = &[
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
        name: "jit_fast_tlb_hits",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "JIT fast-TLB hits",
    },
    MetricDesc {
        name: "jit_fast_tlb_misses",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "JIT fast-TLB misses",
    },
    MetricDesc {
        name: "slow_loads",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "loads handled by the JIT slow memory helper",
    },
    MetricDesc {
        name: "slow_stores",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "stores handled by the JIT slow memory helper",
    },
    MetricDesc {
        name: "sfence_count",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "SFENCE.VMA instructions executed",
    },
    MetricDesc {
        name: "satp_writes",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "writes to the satp CSR",
    },
];

impl MetricsSource for RiscvCpu {
    fn metric_descs(&self) -> &[MetricDesc] {
        RISCV_CPU_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let (compiled, executed, invalidations) = self
            .jit
            .as_ref()
            .map(|jit| jit.stats())
            .unwrap_or((0, 0, 0));
        let (fast_hits, fast_misses) = self
            .jit
            .as_ref()
            .map(|jit| jit.cache_stats())
            .unwrap_or((0, 0));
        let fallbacks = self
            .jit
            .as_ref()
            .map(|jit| jit.fallback_count())
            .unwrap_or(0);
        vec![
            MetricSample {
                name: "instructions",
                value: self.arch.insn_count,
            },
            MetricSample {
                name: "jit_blocks_compiled",
                value: compiled,
            },
            MetricSample {
                name: "jit_blocks_executed",
                value: executed,
            },
            MetricSample {
                name: "jit_invalidations",
                value: invalidations,
            },
            MetricSample {
                name: "jit_fallbacks",
                value: fallbacks,
            },
            MetricSample {
                name: "jit_fast_tlb_hits",
                value: fast_hits,
            },
            MetricSample {
                name: "jit_fast_tlb_misses",
                value: fast_misses,
            },
            MetricSample {
                name: "slow_loads",
                value: self.slow_loads,
            },
            MetricSample {
                name: "slow_stores",
                value: self.slow_stores,
            },
            MetricSample {
                name: "sfence_count",
                value: self.sfence_count,
            },
            MetricSample {
                name: "satp_writes",
                value: self.satp_writes,
            },
        ]
    }
}
