//! RISC-V RV64IMA CPU component.

pub mod engine;
pub mod isa;
pub mod machine;
pub mod system;

// Compatibility module paths kept stable for external users and tests.
pub use engine::{jit, mttcg};
pub use isa::{csr, decode, fp_math, mmu, pmp, profile, rvv_census};
pub use machine::smp;
pub use system::{config, description as system_desc};

pub mod cpu {
    pub use crate::machine::{RiscvCpu, RiscvIrqLine};
}

pub mod frontend {
    pub use crate::engine::jit;
    pub use crate::isa::{decode, fp_math};
}

pub use engine::mttcg::RiscvMttcgHart;
pub use isa::profile::{
    CpuProfile, IsaExtensions, RiscvCpuProfile, RiscvCpuType, RiscvProfileTable,
};
pub use machine::debug::{
    DEBUG_REG_CSR_BASE, DEBUG_REG_F0, DEBUG_REG_F31, DEBUG_REG_PC, DEBUG_REG_VREG_BASE,
    DEBUG_REG_X0, DEBUG_REG_X31,
};
pub use machine::metrics::RISCV_CPU_METRICS;
pub use machine::smp::AtomicMonitor;
pub use machine::snapshot::RISCV_SNAPSHOT_VERSION;
pub use machine::{RiscvCpu, RiscvIrqLine};
pub use system::class::{riscv_cpu_class, riscv_cpu_class_with_profiles};
pub use system::config::RiscvCpuConfig;
