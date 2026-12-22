//! Model API shared by the functional and performance K230 AI2D models.
//!
//! The register contract, tile geometry decoder, work counters and metric
//! descriptors are model semantics shared by every AI2D implementation; the
//! functional device and the independent performance model both depend on
//! this crate without depending on each other.

pub mod job;
pub mod metrics;
pub mod snapshot;
pub mod timing;
pub mod work_counters;

pub use job::{decode, execute, validate_dma, Outcome, TileConfig};
pub use snapshot::PerfSnapshot;
pub use timing::{Ai2dTiming, Ai2dTimingBreakdown};
pub use work_counters::{measure, Ai2dWorkCounters};

/// Canonical manifest kind of the AI2D component class.
pub const KIND: &str = "rhetsim-k230-ai2d";

/// MMIO window size.
pub const MMIO_SIZE: u64 = 0x400;

/// Last 32-bit word of the `calc_enable` group; bit 31 triggers the job.
pub const REG_CALC_ENABLE_WORD: u64 = 0x8C;
/// Interrupt number (u16): 0 ok, 1 timeout, 2 write exception.
pub const REG_INTR_NUM: u64 = 0x90;
/// Interrupt clear: bit 0 write-one-to-clear.
pub const REG_INTR_CLEAR: u64 = 0xA0;
/// Busy/stop control.
pub const REG_STOP_BUSY: u64 = 0xB0;
/// Watchdog configuration.
pub const REG_WCD: u64 = 0xC0;

/// Interrupt status: job completed normally.
pub const INTR_OK: u16 = 0;
/// Interrupt status: watchdog timeout.
pub const INTR_TIMEOUT: u16 = 1;
/// Interrupt status: write exception.
pub const INTR_EXCEPTION: u16 = 2;

/// Typed manifest configuration for the AI2D.
#[derive(
    Debug, Clone, Default, serde::Deserialize, serde::Serialize, rhetsim_kit::ComponentConfig,
)]
pub struct Ai2dConfig {
    /// MMIO base; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// DMA initiator id.
    #[serde(default)]
    pub initiator_id: Option<u32>,
}
