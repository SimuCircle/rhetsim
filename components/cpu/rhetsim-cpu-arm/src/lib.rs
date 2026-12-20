//! AArch64 CPU component

pub mod cpu;
pub mod engine;
pub mod isa;
pub mod system;

// Compatibility module paths kept stable for external users and tests.
pub use cpu::debug::{
    DEBUG_REG_CSR_BASE, DEBUG_REG_F0, DEBUG_REG_F31, DEBUG_REG_PC, DEBUG_REG_SYSREG_BASE,
    DEBUG_REG_VREG_BASE, DEBUG_REG_X0, DEBUG_REG_X30, DEBUG_REG_X31,
};
pub use cpu::snapshot::ARM_SNAPSHOT_VERSION;
pub use cpu::state::ArmCpu;
pub use engine::jit;
pub use isa::{decode, mmu, profile, sysreg};
pub use system::class::{arm_cpu_class, arm_cpu_class_with_profiles};
pub use system::config;
pub use system::config::ArmCpuConfig;
pub use system::description as system_desc;

pub mod frontend {
    pub use crate::engine::jit;
    pub use crate::isa::{decode, sysreg};
}
