//! RISC-V RV64IMA CPU component

pub mod config;
pub mod cpu;
pub mod csr;
pub mod frontend;
pub mod mmu;
pub mod mttcg;
pub mod pmp;
pub mod profile;
pub mod rvv_census;
pub mod smp;
pub mod system_desc;

// ISA definitions and the JIT live in this component. Re-export them so the
// public paths (`rhetsim_cpu_riscv::decode`, `::fp`, `::jit`, `::profile`)
// stay stable.
pub use frontend::{decode, fp, jit};

use rhetsim_kit::behavior::{
    AssetRequirement, BootBehavior, BootRequirements, ComponentBehavior, ServiceRequirement,
};
use rhetsim_kit::boot::AssetKind;
use rhetsim_kit::error::OmniError;
use rhetsim_kit::system_desc::{
    SystemDescFormat, SystemDescriptionBehavior, SystemDescriptionRequirement,
};
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

pub use config::RiscvCpuConfig;
pub use cpu::{RiscvCpu, RiscvIrqLine};
pub use mttcg::RiscvMttcgHart;
pub use profile::{CpuProfile, IsaExtensions, RiscvCpuType};
pub use smp::AtomicMonitor;

/// Boot-flow requirements of a RISC-V machine core: firmware is mandatory and
/// the domain must provide main memory, a timer source and an interrupt
/// provider.
fn riscv_boot_behavior() -> ComponentBehavior {
    ComponentBehavior::new()
        .with_system_description(SystemDescriptionBehavior {
            formats: system_desc::behavior_formats(),
        })
        .with_boot(BootBehavior {
            description: Some(SystemDescriptionRequirement {
                format: SystemDescFormat::Dtb,
            }),
            requirements: BootRequirements {
                assets: vec![
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::FIRMWARE),
                        required: true,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::KERNEL),
                        required: false,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::INITRD),
                        required: false,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::DTB),
                        required: false,
                    },
                ],
                services: vec![
                    ServiceRequirement {
                        role: ComponentRole::MainMemory,
                        min: 1,
                    },
                    ServiceRequirement {
                        role: ComponentRole::TimerSource,
                        min: 1,
                    },
                    ServiceRequirement {
                        role: ComponentRole::IrqProvider,
                        min: 1,
                    },
                ],
            },
        })
}

/// Component class metadata and factory for the RISC-V CPU.
pub fn riscv_cpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-cpu-riscv", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(riscv_boot_behavior())
        .caps(UnitCaps::EXECUTABLE)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(system_desc::describer)
        .profiles(&profile::profile_descriptors())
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
