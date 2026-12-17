//! RISC-V RV64IMA CPU component

pub mod config;
pub mod cpu;
pub mod csr;
pub mod frontend;
pub mod mmu;
pub mod mttcg;
pub mod pmp;
mod rvv_census;
pub mod smp;

// ISA definitions and the JIT live in this component. Re-export them so the
// public paths (`rhetsim_cpu_riscv::decode`, `::fp`, `::jit`, `::profile`)
// stay stable.
pub use frontend::{decode, fp, jit, profile};

use rhetsim_kit::behavior::{BootRole, ComponentBehavior};
use rhetsim_kit::rhetsim_core::error::OmniError;
use rhetsim_kit::rhetsim_core::unit::UnitCaps;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

pub use config::RiscvCpuConfig;
pub use cpu::{RiscvCpu, RiscvIrqLine};
pub use mttcg::RiscvMttcgHart;
pub use profile::{CpuProfile, IsaExtensions, RiscvCpuType};
pub use smp::AtomicMonitor;

/// Component class metadata and factory for the RISC-V CPU.
pub fn riscv_cpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-cpu-riscv", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_boot_role(BootRole::Cpu))
        .caps(UnitCaps::EXECUTABLE)
        .roles(&[ComponentRole::Executable, ComponentRole::BootProtocol])
        .config::<RiscvCpuConfig>()
        .unit_factory(|ctx| {
            let config: RiscvCpuConfig = ctx.config()?;
            let cpu = config
                .build(
                    ctx.id.as_str(),
                    ctx.mem_bus.clone(),
                    config::DEFAULT_MEM_BASE,
                )
                .map_err(OmniError::InvalidConfig)?;
            Ok(Box::new(cpu))
        })
        .build()
}

rhetsim_kit::register_component!(riscv_cpu_class, RISCV_CPU_CLASS_REGISTRATION);
