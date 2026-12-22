//! Model API shared by the functional and performance K230 KPU models.
//!
//! The GNNE ISA table, shared configuration state, register contract,
//! job trace, count-only replay analysis, analytical timing/report model,
//! metric descriptors and typed component configuration are model semantics
//! shared by every KPU implementation. Model crates depend on this API (and
//! foundation) without depending on the functional class crate.

pub mod analyze;
pub mod isa;
pub mod report;
pub mod snapshot;
pub mod state;
pub mod timing;
pub mod work_counters;

pub use snapshot::PerfSnapshot;

use rhetsim_kit::metrics::{MetricDesc, MetricKind, MetricUnit};

/// Canonical manifest kind of the KPU component class.
pub const KIND: &str = "rhetsim-kpu-k230";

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

/// Instruction budget used when the timeout register is zero.
pub const DEFAULT_STEP_BUDGET: u64 = 50_000_000;
/// Hard cap on the per-job instruction budget.
pub const MAX_STEP_BUDGET: u64 = 200_000_000;
/// Upper bound on a job's program snapshot (`[start_pc, end_pc]` + 4).
pub const MAX_PROGRAM_BYTES: u64 = 4 << 20;
/// Number of internal L2 banks selected by address bits [31:28].
pub const L2_BANKS: usize = 16;
/// Capacity of one L2 bank (the vendor C-model allocates 4 MiB per bank).
pub const L2_BANK_SIZE: usize = 4 << 20;
/// Upper bound on a single guest-controlled tensor allocation or transfer.
pub const MAX_TENSOR_BYTES: u64 = 64 << 20;
/// Upper bound on an individual guest-controlled tensor dimension.
pub const MAX_TENSOR_DIM: u64 = 1 << 16;
/// Upper bound on inner-loop work for one guest compute instruction.
pub const MAX_COMPUTE_OPS: u64 = 64 << 20;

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
        description: "jobs rejected by fault, bad PC range, allocation limit or timeout",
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
    Debug, Clone, Default, serde::Deserialize, serde::Serialize, rhetsim_kit::ComponentConfig,
)]
pub struct KpuConfig {
    /// MMIO base; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// DMA initiator id.
    #[serde(default)]
    pub initiator_id: Option<u32>,
}
