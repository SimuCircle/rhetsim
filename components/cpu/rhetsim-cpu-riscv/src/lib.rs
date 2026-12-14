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

use rhetsim_component::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_core::error::OmniError;
use rhetsim_core::unit::UnitCaps;

pub use cpu::{RiscvCpu, RiscvIrqLine};
pub use profile::{CpuProfile, IsaExtensions, RiscvCpuType};
pub use smp::AtomicMonitor;

pub fn register() {}

/// Component class metadata and factory for the RISC-V CPU.
pub fn riscv_cpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-cpu-riscv", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::EXECUTABLE)
        .roles(&[ComponentRole::Executable])
        .unit_factory(|ctx| {
            let mem_base = ctx
                .config
                .get("mem_base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x8000_0000);
            let name = ctx
                .config
                .get("cpu_type")
                .and_then(|value| value.as_str())
                .or_else(|| ctx.config.get("isa").and_then(|value| value.as_str()))
                .unwrap_or_else(|| RiscvCpuType::default().name());
            let cpu_type = RiscvCpuType::parse(name).map_err(OmniError::InvalidConfig)?;
            cpu_type
                .ensure_implemented()
                .map_err(OmniError::InvalidConfig)?;
            if let Some(bus) = ctx.mem_bus.clone() {
                Ok(Box::new(RiscvCpu::with_bus_type(
                    ctx.id.as_str(),
                    bus,
                    mem_base,
                    cpu_type,
                )))
            } else {
                let mem_size = ctx
                    .config
                    .get("mem_size")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(64 * 1024) as usize;
                Ok(Box::new(RiscvCpu::new_with_type(
                    ctx.id.as_str(),
                    mem_size,
                    mem_base,
                    cpu_type,
                )))
            }
        })
        .build()
}

rhetsim_component::register_component!(riscv_cpu_class, RISCV_CPU_CLASS_REGISTRATION);
