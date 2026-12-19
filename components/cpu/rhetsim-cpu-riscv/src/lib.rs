//! RISC-V RV64IMA CPU component.

pub mod engine;
pub mod isa;
pub mod machine;
pub mod system;

// Compatibility module paths kept stable for external users and tests.
pub use engine::{jit, mttcg};
pub use isa::{csr, decode, fp, mmu, pmp, profile, rvv_census};
pub use machine::smp;
pub use system::{config, description as system_desc};

pub mod cpu {
    pub use crate::machine::{RiscvCpu, RiscvIrqLine};
}

pub mod frontend {
    pub use crate::engine::jit;
    pub use crate::isa::{decode, fp};
}

pub use engine::mttcg::RiscvMttcgHart;
pub use isa::profile::{CpuProfile, IsaExtensions, RiscvCpuType};
pub use machine::smp::AtomicMonitor;
pub use machine::{RiscvCpu, RiscvIrqLine};
pub use system::class::riscv_cpu_class;
pub use system::config::RiscvCpuConfig;
