//! Model API shared by the functional and performance K230 KPU models.
//!
//! The GNNE ISA table, shared configuration state, register contract,
//! metric descriptors and typed component configuration are model semantics
//! shared by every KPU implementation. Model crates depend on this API (and
//! foundation) without depending on the functional class crate.

pub mod isa;
pub mod vm;

use rhetsim_component::rhetsim_core::metrics::{MetricDesc, MetricKind, MetricUnit};

/// Canonical manifest kind of the KPU component class.
pub const KIND: &str = "rhetsim-accel-kpu";

/// MMIO window: KPU configuration + FFT window.
pub const MMIO_SIZE: u64 = 0xC00;

/// Vector instruction cache configuration (unused by the demo runtime).
pub const REG_ICACHE_CFG: u64 = 0x0F0;
/// Program start PC (u32).
pub const REG_START_PC: u64 = 0x100;
/// Program end PC (u32).
pub const REG_END_PC: u64 = 0x104;
/// Breakpoint PC (u32).
pub const REG_BREAKPOINT_PC: u64 = 0x108;
/// Control register: value bits [31:0], write mask bits [63:32].
pub const REG_CTRL: u64 = 0x128;
/// Status word 0; word 1 holds the per-unit status.
pub const REG_STATUS: u64 = 0x130;
/// AI2D PC handshake (written by the GNNE when it drives AI2D).
pub const REG_AI2D_PC: u64 = 0x180;
/// Watchdog timeout in microseconds.
pub const REG_TIME_OUT: u64 = 0x190;
/// Clock-gate switch.
pub const REG_CLK_GATE: u64 = 0x200;

/// Enable the KPU.
pub const CTRL_ENABLE: u32 = 1 << 0;
/// Clear the CPU interrupt.
pub const CTRL_CPU_INTR_CLEAR: u32 = 1 << 2;
/// Enter debug mode.
pub const CTRL_DEBUG_MODE: u32 = 1 << 3;

/// CPU-visible KPU L2 window.
pub const L2_WINDOW_BASE: u64 = 0x8000_0000;
/// Size of the tensor address table window.
pub const L2_WINDOW_LEN: usize = 512;

/// `kpu_work_status` field shift in status word 0.
pub const STATUS_WORK_SHIFT: u32 = 14;
/// `reset_status` field shift in status word 0.
pub const STATUS_RESET_SHIFT: u32 = 24;
/// CPU interrupt status bit.
pub const STATUS_INTR: u64 = 1 << 31;

/// Work status: idle.
pub const WORK_IDLE: u64 = 0;
/// Work status: running.
pub const WORK_RUNNING: u64 = 1;
/// Work status: pending.
pub const WORK_PENDING: u64 = 2;
/// Work status: error.
pub const WORK_ERROR: u64 = 3;

/// Metrics exposed by every KPU model.
pub const KPU_METRICS: &[MetricDesc] = &[
    MetricDesc {
        name: "jobs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "completed jobs",
    },
    MetricDesc {
        name: "failed_jobs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "jobs rejected by replay or timeout",
    },
    MetricDesc {
        name: "kpu_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "executed (functional) or replayed (performance) steps",
    },
    MetricDesc {
        name: "last_duration_ns",
        unit: MetricUnit::Nanoseconds,
        kind: MetricKind::Gauge,
        invariant: false,
        description: "last modeled job duration",
    },
    MetricDesc {
        name: "instructions",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "replayed instructions",
    },
    MetricDesc {
        name: "scalar_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "scalar/control instructions",
    },
    MetricDesc {
        name: "control_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "ALU/control/config instructions",
    },
    MetricDesc {
        name: "l2_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "L2/DDR tensor mover instructions",
    },
    MetricDesc {
        name: "conv_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "conv/PU/DM/ACT0 instructions",
    },
    MetricDesc {
        name: "mfu_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "MFU instructions",
    },
    MetricDesc {
        name: "pdp_steps",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "PDP0 instructions",
    },
    MetricDesc {
        name: "macs",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "MAC operations",
    },
    MetricDesc {
        name: "mfu_elements",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "MFU element operations",
    },
    MetricDesc {
        name: "pdp_elements",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "PDP element operations",
    },
    MetricDesc {
        name: "act0_elements",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: false,
        description: "ACT0 element operations",
    },
    MetricDesc {
        name: "l2_read_bytes",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: false,
        description: "L2 tensor read bytes",
    },
    MetricDesc {
        name: "l2_write_bytes",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: false,
        description: "L2 tensor write bytes",
    },
    MetricDesc {
        name: "ddr_read_bytes",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: false,
        description: "DDR tensor read bytes",
    },
    MetricDesc {
        name: "ddr_write_bytes",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: false,
        description: "DDR tensor write bytes",
    },
    MetricDesc {
        name: "fetch_bytes",
        unit: MetricUnit::Bytes,
        kind: MetricKind::Counter,
        invariant: false,
        description: "instruction fetch bytes",
    },
];

/// Typed manifest configuration for the KPU.
#[derive(
    Debug, Clone, Default, serde::Deserialize, serde::Serialize, rhetsim_component::ComponentConfig,
)]
pub struct KpuConfig {
    /// MMIO base; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// DMA initiator id.
    #[serde(default)]
    pub initiator_id: Option<u32>,
}
