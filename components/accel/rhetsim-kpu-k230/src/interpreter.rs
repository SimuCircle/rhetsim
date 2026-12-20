//! Functional interpreter core for the K230 KPU (GNNE) program.
//!
//! Semantics follow the vendor C-model (`nncase.simulator.k230.sc`) for the
//! instructions implemented here:
//!
//! - `g_gp_reg` is a 32-entry `u32` file; writes to `x0` are discarded.
//! - 32-bit instructions advance `pc` by 4, 16-bit instructions by 2.
//! - Branch and `JAL` targets are `pc + sign_extend(offset)`; `JALR` targets
//!   `gpr[rs] + sign_extend(offset12)`. `JAL`/`JALR` link `pc + 4`.
//! - `ADDI` sign-extends its 12-bit immediate; `LUI`/`AUIPC` shift the
//!   20-bit immediate left by 12.
//! - Shape registers pack `(n << 48) | (c << 32) | (h << 16) | w` from GPRs.
//! - `MMU_CONF` records the `(start, depth)` pair per MMU id; `MMU_SETID`
//!   replaces the bank nibble of a GPR address.
//! - CCR instructions are ordering annotations in the hardware; the C-model
//!   treats them as no-ops, and so does this interpreter (they are recorded
//!   for observability only).
//!
//! Compute instructions (L2/DM/PU/MFU/AI2D/ACT) are not implemented yet and
//! return [`Fault::Unsupported`], so a program that reaches one stops with a
//! diagnosable fault instead of hanging.

use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::OmniError;
use rhetsim_kit::security::SecurityWorld;

pub use rhetsim_kpu_k230_model_api::state::{
    ConvState, L2Config, L2LoadWConfig, MfuAct1Config, PdpState, Strides,
};
use std::fmt;

mod conv;
mod execute;
mod memory;
mod mfu;
mod numeric;
mod pdp;

pub use numeric::{f16_to_f32, f32_to_f16};

/// GP register index of the zero register.
const ZERO: usize = 0;

/// MMU item recorded by `MMU_CONF`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MmuItem {
    /// Start address (one 8-byte unit per count in the C-model dump path).
    pub start: u32,
    /// Depth in 8-byte units.
    pub depth: u32,
}

/// Why the program stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// `END` executed.
    End { pc: u32, steps: u64 },
    /// `INTR` executed; `num` is the value of the register operand.
    Interrupt { pc: u32, num: u32, steps: u64 },
    /// The program counter left `[start, end]`.
    PcOutOfRange { pc: u32, steps: u64 },
    /// The instruction budget was exhausted.
    StepLimit { pc: u32, steps: u64 },
}

impl Stop {
    /// Program counter at the stop point.
    pub fn pc(&self) -> u32 {
        match self {
            Stop::End { pc, .. }
            | Stop::Interrupt { pc, .. }
            | Stop::PcOutOfRange { pc, .. }
            | Stop::StepLimit { pc, .. } => *pc,
        }
    }

    /// Number of executed instructions.
    pub fn steps(&self) -> u64 {
        match self {
            Stop::End { steps, .. }
            | Stop::Interrupt { steps, .. }
            | Stop::PcOutOfRange { steps, .. }
            | Stop::StepLimit { steps, .. } => *steps,
        }
    }
}

/// A program fault. Faults never panic and never hang the caller.
#[derive(Debug)]
pub enum Fault {
    /// Instruction fetch or data access failed on the memory bus.
    Memory { pc: u32, error: OmniError },
    /// The opcode is not in the ISA table.
    UnknownInstruction { pc: u32, opcode: u8 },
    /// The instruction is decoded but its execution is not modeled yet.
    Unsupported { pc: u32, mnemonic: &'static str },
    /// Signed or unsigned division/remainder by zero.
    DivideByZero { pc: u32, mnemonic: &'static str },
    /// An L2 bank address is outside the modeled bank.
    L2OutOfRange { pc: u32, addr: u32, len: usize },
    /// Guest-controlled dimensions, addresses, or byte sizes overflowed or
    /// exceeded the model's bounded tensor/transfer limit.
    DimensionOverflow { pc: u32, mnemonic: &'static str },
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Memory { pc, error } => {
                write!(f, "memory fault at pc={pc:#010x}: {error}")
            }
            Fault::UnknownInstruction { pc, opcode } => {
                write!(f, "unknown opcode {opcode:#04x} at pc={pc:#010x}")
            }
            Fault::Unsupported { pc, mnemonic } => {
                write!(f, "unsupported instruction {mnemonic} at pc={pc:#010x}")
            }
            Fault::DivideByZero { pc, mnemonic } => {
                write!(f, "division by zero ({mnemonic}) at pc={pc:#010x}")
            }
            Fault::L2OutOfRange { pc, addr, len } => {
                write!(
                    f,
                    "L2 access {addr:#010x}+{len} outside the bank at pc={pc:#010x}"
                )
            }
            Fault::DimensionOverflow { pc, mnemonic } => {
                write!(
                    f,
                    "dimension or size overflow ({mnemonic}) at pc={pc:#010x}"
                )
            }
        }
    }
}

impl std::error::Error for Fault {}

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

/// Build a dimension/size fault for guest-controlled tensor arithmetic.
pub(super) fn dimension_fault(pc: u32, mnemonic: &'static str) -> Fault {
    Fault::DimensionOverflow { pc, mnemonic }
}

/// Interpreted GNNE machine state.
pub struct Interpreter<'a> {
    bus: &'a MemBus,
    initiator: u32,
    world: SecurityWorld,
    gpr: [u32; 32],
    shape: [u64; 8],
    ccr: [u32; 32],
    ccr_count: u32,
    mmu: [MmuItem; 16],
    pc: u32,
    l2: Vec<Vec<u8>>,
    l2_load_conf: L2Config,
    l2_store_conf: L2Config,
    l2_load_w_conf: L2LoadWConfig,
    mfu_act1: MfuAct1Config,
    conv: ConvState,
    pdp: PdpState,
    /// Raw per-element accumulators of the split-conv psum path (i32, as in
    /// the C-model) or quantized u8 values when ACT0 targets the psum.
    pub psum: Vec<i32>,
    psum_shape: Shape,
    /// `L2_LOAD_W` destination address and packed weight-row length. The
    /// `DM_LOAD_W` that consumes a block picks the row length recorded for
    /// its own address, not whichever `L2_LOAD_W` ran last.
    weight_rows: Vec<(u32, u32)>,
}

impl<'a> Interpreter<'a> {
    /// Create a VM that accesses memory through `bus` as `initiator` in `world`.
    pub fn new(bus: &'a MemBus, initiator: u32, world: SecurityWorld) -> Self {
        Self::with_l2_storage(
            bus,
            initiator,
            world,
            (0..L2_BANKS).map(|_| vec![0u8; L2_BANK_SIZE]).collect(),
        )
    }

    /// Create a VM over caller-owned L2 banks. The KPU's internal L2 is
    /// device state that persists across jobs, so the device moves its
    /// banks into each VM and takes them back after the run.
    pub fn with_l2_storage(
        bus: &'a MemBus,
        initiator: u32,
        world: SecurityWorld,
        l2: Vec<Vec<u8>>,
    ) -> Self {
        Self {
            bus,
            initiator,
            world,
            gpr: [0; 32],
            shape: [0; 8],
            ccr: [0; 32],
            ccr_count: 0,
            mmu: [MmuItem::default(); 16],
            pc: 0,
            l2,
            l2_load_conf: L2Config::default(),
            l2_store_conf: L2Config::default(),
            l2_load_w_conf: L2LoadWConfig::default(),
            mfu_act1: MfuAct1Config::default(),
            conv: ConvState::default(),
            pdp: PdpState::default(),
            psum: Vec::new(),
            psum_shape: Shape::default(),
            weight_rows: Vec::new(),
        }
    }

    /// Return the L2 banks so the device can keep them across jobs.
    pub fn into_l2(self) -> Vec<Vec<u8>> {
        self.l2
    }

    /// Current program counter.
    pub fn pc(&self) -> u32 {
        self.pc
    }

    /// Read a GPR (`x0` is always zero).
    pub fn gpr(&self, index: usize) -> u32 {
        self.gpr[index.min(31)]
    }

    /// Write a GPR (`x0` writes are discarded).
    pub fn set_gpr(&mut self, index: usize, value: u32) {
        let index = index.min(31);
        if index != ZERO {
            self.gpr[index] = value;
        }
    }

    /// Shape register value (packed `n/c/h/w`).
    pub fn shape(&self, index: usize) -> u64 {
        self.shape[index.min(7)]
    }

    /// MMU item recorded by `MMU_CONF`.
    pub fn mmu(&self, index: usize) -> MmuItem {
        self.mmu[index.min(15)]
    }

    /// CCR value (`CCR_SET`/`CCR_CLR` bookkeeping).
    pub fn ccr(&self, index: usize) -> u32 {
        self.ccr[index.min(31)]
    }

    /// Number of CCRs declared by the last `CCR_DECL`.
    pub fn ccr_count(&self) -> u32 {
        self.ccr_count
    }

    /// Run the program at `[start_pc, end_pc]` (both inclusive, byte
    /// addresses) until it stops, faults, or `max_steps` instructions have
    /// executed.
    pub fn run(&mut self, start_pc: u32, end_pc: u32, max_steps: u64) -> Result<Stop, Fault> {
        self.pc = start_pc;
        let mut steps = 0u64;
        loop {
            if steps >= max_steps {
                return Ok(Stop::StepLimit { pc: self.pc, steps });
            }
            if self.pc < start_pc || self.pc > end_pc {
                return Ok(Stop::PcOutOfRange { pc: self.pc, steps });
            }
            let (insn, used) = self.fetch(self.pc)?;
            steps += 1;
            if let Some(stop) = self.execute(&insn, used, steps)? {
                return Ok(stop);
            }
        }
    }

    /// Current raw psum buffer (i32 per element, row-major per channel).
    pub fn psum(&self) -> &[i32] {
        &self.psum
    }
}

/// Tensor dimensions packed in a shape register.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shape {
    pub n: u32,
    pub c: u32,
    pub h: u32,
    pub w: u32,
}

/// Unpack `SS_PACK_SHAPE` (`n << 48 | c << 32 | h << 16 | w`).
fn unpack_shape(value: u64) -> Shape {
    Shape {
        n: ((value >> 48) & 0xffff) as u32,
        c: ((value >> 32) & 0xffff) as u32,
        h: ((value >> 16) & 0xffff) as u32,
        w: (value & 0xffff) as u32,
    }
}

/// Unpack `SS_PACK_STRIDE` (`n << 32 | c << 16 | h`).
fn strides(value: u64) -> Strides {
    Strides {
        n: ((value >> 32) & 0xffff) as u32,
        c: ((value >> 16) & 0xffff) as u32,
        h: (value & 0xffff) as u32,
    }
}
