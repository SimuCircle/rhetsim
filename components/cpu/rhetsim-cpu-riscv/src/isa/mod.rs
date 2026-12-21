//! RISC-V ISA semantics: architecture state and instruction execution.

pub mod arch;
pub(crate) mod bitmanip;
pub mod csr;
mod execute;
mod fp_exec;
pub mod fp_math;
pub mod memory;
pub mod mmu;
pub mod pmp;
pub mod profile;
pub mod rvv_census;
mod thead;
mod vector_alu;
mod vector_cfg;
mod vector_fp;
mod vector_mem;
pub(crate) mod vector_util;

pub use arch::{ArchState, StepOutcome};
pub use memory::MemoryOps;
pub use rhetsim_riscv_isa as decode;
use rhetsim_riscv_isa::Instruction;

use crate::isa::vector_util::*;
