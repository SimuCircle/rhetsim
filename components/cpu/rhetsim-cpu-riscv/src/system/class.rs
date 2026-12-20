//! Component class metadata and factory for the RISC-V CPU.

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

use crate::isa::profile::RiscvProfileTable;
use crate::system::config::RiscvCpuConfig;
use crate::system::description;
use std::sync::Arc;

/// Boot-flow requirements of a RISC-V machine core: firmware is mandatory and
/// the domain must provide main memory, a timer source and an interrupt
/// provider.
fn riscv_boot_behavior() -> ComponentBehavior {
    ComponentBehavior::new()
        .with_system_description(SystemDescriptionBehavior {
            formats: description::behavior_formats(),
            interrupt_spec: None,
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

/// Component class metadata and factory for the RISC-V CPU using the
/// built-in component profile table.
pub fn riscv_cpu_class() -> Result<ComponentClass, ComponentError> {
    riscv_cpu_class_with_profiles(RiscvProfileTable::builtin())
}

/// Component class metadata and factory for the RISC-V CPU with a
/// component-owned profile table.
///
/// The same table drives configuration validation, system description and
/// unit construction, so a test catalog can register a same-ISA profile
/// without touching platform code.
pub fn riscv_cpu_class_with_profiles(
    profiles: RiscvProfileTable,
) -> Result<ComponentClass, ComponentError> {
    let profiles = Arc::new(profiles);
    let descriptors = profiles.descriptors();
    let validate_profiles = Arc::clone(&profiles);
    let describer_profiles = Arc::clone(&profiles);
    let factory_profiles = Arc::clone(&profiles);
    ComponentClass::builder("rhetsim-cpu-riscv", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(riscv_boot_behavior())
        .caps(UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::SNAPSHOTTABLE)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(move |unit| {
            description::describer_with_profiles(unit, Arc::clone(&describer_profiles))
        })
        .profiles(&descriptors)
        .config::<RiscvCpuConfig>()
        .config_validator(move |value| {
            let _ = RiscvCpuConfig::from_json_with_profiles(value, &validate_profiles)?;
            Ok(())
        })
        .unit_factory(move |ctx| {
            let config = RiscvCpuConfig::from_json_with_profiles(ctx.config, &factory_profiles)
                .map_err(OmniError::InvalidConfig)?;
            let cpu = config
                .build_with_profiles(
                    ctx.id.as_str(),
                    ctx.mem_bus.clone(),
                    crate::system::config::DEFAULT_MEM_BASE,
                    &factory_profiles,
                )
                .map_err(OmniError::InvalidConfig)?;
            Ok(Box::new(cpu))
        })
        .build()
}

rhetsim_kit::register_component!(riscv_cpu_class, RISCV_CPU_CLASS_REGISTRATION);
