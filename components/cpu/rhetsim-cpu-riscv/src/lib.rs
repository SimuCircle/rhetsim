//! RISC-V RV64IMA CPU component

pub mod cpu;
pub mod csr;
pub mod frontend;
pub mod mmu;
pub mod pmp;
mod rvv_census;
pub mod smp;

// ISA definitions and the JIT live in this component. Re-export them so the
// public paths (`rhetsim_cpu_riscv::decode`, `::fp`, `::jit`, `::profile`)
// stay stable.
pub use frontend::{decode, fp, jit, profile};

pub use cpu::{RiscvCpu, RiscvIrqLine};
pub use profile::{CpuProfile, IsaExtensions, RiscvCpuType};
pub use smp::AtomicMonitor;

pub fn register() {}
