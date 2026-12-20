//! NPU component configuration, model evidence, and ComponentClass factory.

use super::device::Npu;
use super::metrics::NPU_METRICS;
use super::regs::npu_register_map;
use crate::timing::NpuTiming;
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ConfidenceLevel, ModelDesc,
    ModelEvidence, ModelGuarantees, ModelTolerance,
};
use rhetsim_kit::unit::UnitCaps;

/// Typed manifest configuration for the NPU.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct NpuConfig {
    /// MMIO base address.
    #[serde(default)]
    pub base: Option<u64>,
    /// MAC clock in Hz (timed fidelities only).
    #[serde(default)]
    pub clock_hz: Option<u64>,
    /// INT8 MACs per cycle.
    #[serde(default)]
    pub macs_per_cycle: Option<u32>,
    /// Internal SRAM bandwidth in bytes per nanosecond.
    #[serde(default)]
    pub sram_bytes_per_ns: Option<u64>,
    /// DMA bandwidth in bytes per nanosecond.
    #[serde(default)]
    pub dma_bytes_per_ns: Option<u64>,
    /// DMA bandwidth in GB/s; used when `dma_bytes_per_ns` is absent.
    #[serde(default)]
    pub bandwidth_gbps: Option<u64>,
    /// Fixed DMA latency in nanoseconds.
    #[serde(default)]
    pub dma_latency_ns: Option<u64>,
    /// Per-descriptor queue overhead in nanoseconds.
    #[serde(default)]
    pub queue_overhead_ns: Option<u64>,
    /// Outstanding descriptors before backpressure.
    #[serde(default)]
    pub queue_depth: Option<u32>,
    /// Boundary-owned DMA port to use instead of the local bus.
    #[serde(default)]
    pub dma_port: Option<String>,
}

impl NpuConfig {
    /// Resolve the analytical timing model for a fidelity level.
    fn timing(&self, level: FidelityLevel) -> Option<NpuTiming> {
        let mut timing = NpuTiming::for_fidelity(level)?;
        if let Some(value) = self.clock_hz {
            timing.clock_hz = value;
        }
        if let Some(value) = self.macs_per_cycle {
            timing.macs_per_cycle = value;
        }
        if let Some(value) = self.sram_bytes_per_ns {
            timing.sram_bytes_per_ns = value;
        }
        if let Some(value) = self.dma_bytes_per_ns.or(self.bandwidth_gbps) {
            timing.dma_bytes_per_ns = value;
        }
        if let Some(value) = self.dma_latency_ns {
            timing.dma_latency_ns = value;
        }
        if let Some(value) = self.queue_overhead_ns {
            timing.queue_overhead_ns = value;
        }
        if let Some(value) = self.queue_depth {
            timing.queue_depth = value;
        }
        Some(timing)
    }
}

fn npu_evidence(method: &str) -> ModelEvidence {
    ModelEvidence::analytical(method)
        .reference("components/accel/rhetsim-npu-selfdef/src/timing.rs (NpuTiming)")
        .confidence(ConfidenceLevel::Low, None)
}

/// Component class metadata and factory for the NPU.
pub fn npu_class() -> Result<ComponentClass, ComponentError> {
    const FIDELITIES: &[FidelityLevel] = &[
        FidelityLevel::Functional,
        FidelityLevel::Analytical,
        FidelityLevel::Loose,
        FidelityLevel::Approximate,
    ];
    ComponentClass::builder("rhetsim-npu-selfdef", ComponentCategory::Accelerator)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::IrqSource,
            ComponentRole::DmaInitiator,
        ])
        .fidelities(FIDELITIES)
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional)
                .guarantees(ModelGuarantees::FUNCTIONAL)
                .metrics(NPU_METRICS),
            ModelDesc::new("analytical", FidelityLevel::Analytical)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .metrics(NPU_METRICS)
                .evidence(npu_evidence(
                    "NPU resource accounting: MAC issue/SRAM bounds vs DMA latency/bandwidth, compute and memory overlapped; defaults are architectural assumptions, not calibrated",
                )),
            ModelDesc::new("loose", FidelityLevel::Loose)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .metrics(NPU_METRICS)
                .evidence(npu_evidence(
                    "NPU resource accounting: MAC issue/SRAM bounds vs DMA latency/bandwidth, compute and memory overlapped; defaults are architectural assumptions, not calibrated",
                ))
                .tolerance(ModelTolerance::new(
                    "total_duration_ns",
                    "analytical",
                    0,
                    0,
                )),
            ModelDesc::new("approximate", FidelityLevel::Approximate)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .metrics(NPU_METRICS)
                .evidence(npu_evidence(
                    "NPU resource accounting: MAC issue/SRAM bounds vs DMA latency/bandwidth serialized as a conservative upper bound; defaults are architectural assumptions, not calibrated",
                ))
                .tolerance(ModelTolerance::new("total_duration_ns", "loose", 100, 0)),
        ])
        .config::<NpuConfig>()
        .registers(npu_register_map())
        .unit_factory(|ctx| {
            let config = ctx.config::<NpuConfig>()?;
            let base = config.base.unwrap_or(0);
            let mut npu = match config.timing(ctx.fidelity) {
                Some(timing) => Npu::with_timing(ctx.id.as_str(), base, timing),
                None => Npu::new(ctx.id.as_str(), base),
            };
            npu.set_dma_port(config.dma_port.clone());
            npu.set_clock(ctx.clock());
            npu.set_trace(ctx.trace("rhetsim-npu-selfdef"));
            Ok(Box::new(npu))
        })
        .build()
}
