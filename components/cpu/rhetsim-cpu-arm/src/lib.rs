//! AArch64 CPU component

use rhetsim_kit::error::OmniError;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

pub mod config;
pub mod cpu;
pub mod frontend;
pub mod mmu;
pub mod profile;

// The instruction decoder and the TCG frontend live in this component.
pub use config::ArmCpuConfig;
pub use cpu::ArmCpu;
pub use frontend::decode;

/// Component class metadata and factory for the AArch64 CPU.
pub fn arm_cpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-cpu-arm", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::EXECUTABLE)
        .roles(&[ComponentRole::Executable])
        .profiles(&profile::profile_descriptors())
        .config::<ArmCpuConfig>()
        .unit_factory(|ctx| {
            let config: ArmCpuConfig = ctx.config()?;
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

rhetsim_kit::register_component!(arm_cpu_class, ARM_CPU_CLASS_REGISTRATION);
