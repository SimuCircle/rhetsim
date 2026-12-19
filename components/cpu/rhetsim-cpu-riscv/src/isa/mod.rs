//! RISC-V ISA semantics: pure architecture state and instruction execution.

mod bitmanip;
pub mod csr;
mod execute;
pub mod fp;
mod fp_exec;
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

use rhetsim_kit::mem::{AtomicOp, MemAccessSize};
pub use rhetsim_riscv_isa as decode;
use rhetsim_riscv_isa::Instruction;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::isa::vector_util::*;
use crate::machine::state::RiscvCpu;
