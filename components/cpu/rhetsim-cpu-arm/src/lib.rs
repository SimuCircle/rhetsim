//! AArch64 CPU component

pub mod engine;
pub mod isa;
pub mod machine;
pub mod system;

// Compatibility module paths kept stable for external users and tests.
pub use engine::jit;
pub use isa::{decode, mmu, profile, sysreg};
pub use machine::state::ArmCpu;
pub use system::class::arm_cpu_class;
pub use system::config;
pub use system::config::ArmCpuConfig;
pub use system::description as system_desc;

pub mod cpu {
    pub use crate::machine::state::ArmCpu;
}

pub mod frontend {
    pub use crate::engine::jit;
    pub use crate::isa::{decode, sysreg};
}
