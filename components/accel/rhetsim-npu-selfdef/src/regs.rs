//! NPU MMIO register offsets, status bits, and register-map metadata.

use rhetsim_kit::regs::{Access, RegSpec, RegisterMap};

/// MMIO register offsets.
/// Model-level caps that bound guest-controllable allocations before any
/// Vec/read is attempted (C4 hardening): requests above these are
/// OUT_OF_RANGE, never an allocation.
pub const GEMM_MAX_BYTES: u64 = 64 << 20;
pub const SOFTMAX_MAX_ELEMENTS: usize = 4 << 20;
/// Per-descriptor INT8 GEMM MAC budget (functional model bound against
/// guest-controlled multi-minute host loops).
pub const GEMM_MAX_MACS: u64 = 1 << 20;
/// Per-doorbell cumulative MAC budget shared across queued descriptors.
pub const DOORBELL_MAX_MACS: u64 = 4 << 20;

pub const REG_VERSION: u64 = 0x000;
/// Capability register.
pub const REG_CAPS: u64 = 0x004;
/// Control register.
pub const REG_CONTROL: u64 = 0x008;
/// Status register.
pub const REG_STATUS: u64 = 0x00C;
/// Queue base low word.
pub const REG_QUEUE_BASE_LO: u64 = 0x010;
/// Queue base high word.
pub const REG_QUEUE_BASE_HI: u64 = 0x014;
/// Queue size in descriptors.
pub const REG_QUEUE_SIZE: u64 = 0x018;
/// Queue producer index.
pub const REG_QUEUE_TAIL: u64 = 0x01C;
/// Queue consumer index.
pub const REG_QUEUE_HEAD: u64 = 0x020;
/// Interrupt status (RW1C).
pub const REG_IRQ_STATUS: u64 = 0x024;
/// Interrupt enable.
pub const REG_IRQ_ENABLE: u64 = 0x028;
/// Last error code.
pub const REG_ERROR: u64 = 0x02C;
/// Doorbell.
pub const REG_DOORBELL: u64 = 0x030;

/// Last operation metrics (read-only, low/high words).
pub const REG_LAST_COMPUTE_LO: u64 = 0x040;
pub const REG_LAST_COMPUTE_HI: u64 = 0x044;
pub const REG_LAST_MEMORY_LO: u64 = 0x048;
pub const REG_LAST_MEMORY_HI: u64 = 0x04C;
pub const REG_LAST_DURATION_LO: u64 = 0x050;
pub const REG_LAST_DURATION_HI: u64 = 0x054;
pub const REG_LAST_MACS_LO: u64 = 0x058;
pub const REG_LAST_MACS_HI: u64 = 0x05C;
pub const REG_LAST_BYTES_LO: u64 = 0x060;
pub const REG_LAST_BYTES_HI: u64 = 0x064;
/// Cumulative metrics.
pub const REG_TOTAL_COMPUTE_LO: u64 = 0x068;
pub const REG_TOTAL_COMPUTE_HI: u64 = 0x06C;
pub const REG_TOTAL_MEMORY_LO: u64 = 0x070;
pub const REG_TOTAL_MEMORY_HI: u64 = 0x074;
pub const REG_TOTAL_DURATION_LO: u64 = 0x078;
pub const REG_TOTAL_DURATION_HI: u64 = 0x07C;
pub const REG_TOTAL_MACS_LO: u64 = 0x080;
pub const REG_TOTAL_MACS_HI: u64 = 0x084;
pub const REG_TOTAL_BYTES_LO: u64 = 0x088;
pub const REG_TOTAL_BYTES_HI: u64 = 0x08C;
pub const REG_DESCRIPTOR_COUNT_LO: u64 = 0x090;
pub const REG_DESCRIPTOR_COUNT_HI: u64 = 0x094;

/// MMIO window size.
pub const MMIO_SIZE: u64 = 0x1000;

/// Done interrupt bit.
pub const IRQ_DONE: u32 = 1 << 0;
/// Error interrupt bit.
pub const IRQ_ERROR: u32 = 1 << 1;
/// Queue-empty interrupt bit.
pub const IRQ_QUEUE_EMPTY: u32 = 1 << 2;

/// Device idle.
pub const STATUS_IDLE: u32 = 0;
/// Device busy.
pub const STATUS_BUSY: u32 = 1;
/// Device error.
pub const STATUS_ERROR: u32 = 2;

pub(super) const CAPS: u32 = (1 << 0) | (1 << 2) | (64 << 8);

pub(super) fn npu_register_map() -> RegisterMap {
    let ro = |offset, name, reset| RegSpec::new(offset, name, 4, Access::Ro, reset).special();
    let rw = |offset, name, reset| RegSpec::new(offset, name, 4, Access::Rw, reset);
    RegisterMap {
        registers: vec![
            ro(REG_VERSION, "VERSION", 0),
            ro(REG_CAPS, "CAPS", 0),
            rw(REG_CONTROL, "CONTROL", 0),
            ro(REG_STATUS, "STATUS", u64::from(STATUS_IDLE)),
            rw(REG_QUEUE_BASE_LO, "QUEUE_BASE_LO", 0),
            rw(REG_QUEUE_BASE_HI, "QUEUE_BASE_HI", 0),
            RegSpec::new(REG_QUEUE_SIZE, "QUEUE_SIZE", 4, Access::Rw, 64).preserve(),
            rw(REG_QUEUE_TAIL, "QUEUE_TAIL", 0),
            ro(REG_QUEUE_HEAD, "QUEUE_HEAD", 0),
            RegSpec::new(REG_IRQ_STATUS, "IRQ_STATUS", 4, Access::W1c, 0),
            rw(REG_IRQ_ENABLE, "IRQ_ENABLE", 0),
            ro(REG_ERROR, "ERROR", 0),
            RegSpec::new(REG_DOORBELL, "DOORBELL", 4, Access::Wo, 0),
            ro(REG_LAST_COMPUTE_LO, "LAST_COMPUTE_LO", 0),
            ro(REG_LAST_COMPUTE_HI, "LAST_COMPUTE_HI", 0),
            ro(REG_LAST_MEMORY_LO, "LAST_MEMORY_LO", 0),
            ro(REG_LAST_MEMORY_HI, "LAST_MEMORY_HI", 0),
            ro(REG_LAST_DURATION_LO, "LAST_DURATION_LO", 0),
            ro(REG_LAST_DURATION_HI, "LAST_DURATION_HI", 0),
            ro(REG_LAST_MACS_LO, "LAST_MACS_LO", 0),
            ro(REG_LAST_MACS_HI, "LAST_MACS_HI", 0),
            ro(REG_LAST_BYTES_LO, "LAST_BYTES_LO", 0),
            ro(REG_LAST_BYTES_HI, "LAST_BYTES_HI", 0),
            ro(REG_TOTAL_COMPUTE_LO, "TOTAL_COMPUTE_LO", 0),
            ro(REG_TOTAL_COMPUTE_HI, "TOTAL_COMPUTE_HI", 0),
            ro(REG_TOTAL_MEMORY_LO, "TOTAL_MEMORY_LO", 0),
            ro(REG_TOTAL_MEMORY_HI, "TOTAL_MEMORY_HI", 0),
            ro(REG_TOTAL_DURATION_LO, "TOTAL_DURATION_LO", 0),
            ro(REG_TOTAL_DURATION_HI, "TOTAL_DURATION_HI", 0),
            ro(REG_TOTAL_MACS_LO, "TOTAL_MACS_LO", 0),
            ro(REG_TOTAL_MACS_HI, "TOTAL_MACS_HI", 0),
            ro(REG_TOTAL_BYTES_LO, "TOTAL_BYTES_LO", 0),
            ro(REG_TOTAL_BYTES_HI, "TOTAL_BYTES_HI", 0),
            ro(REG_DESCRIPTOR_COUNT_LO, "DESCRIPTOR_COUNT_LO", 0),
            ro(REG_DESCRIPTOR_COUNT_HI, "DESCRIPTOR_COUNT_HI", 0),
        ],
        arrays: Vec::new(),
    }
}
