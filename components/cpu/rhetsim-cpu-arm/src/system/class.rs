//! Component class metadata and factory for the AArch64 CPU.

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

use crate::isa::profile::ArmProfileTable;
use crate::system::config::ArmCpuConfig;
use crate::system::description;
use std::sync::Arc;

/// Boot-flow requirements of an AArch64 machine core: a kernel image is
/// mandatory; a DTB may be supplied or generated; main memory, an interrupt
/// provider and a timer source must be present in the domain.
fn arm_boot_behavior() -> ComponentBehavior {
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
                        kind: AssetKind::new(AssetKind::KERNEL),
                        required: true,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::DTB),
                        required: false,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::INITRD),
                        required: false,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::FIRMWARE),
                        required: false,
                    },
                ],
                services: vec![
                    ServiceRequirement {
                        role: ComponentRole::MainMemory,
                        min: 1,
                    },
                    ServiceRequirement {
                        role: ComponentRole::IrqProvider,
                        min: 1,
                    },
                    ServiceRequirement {
                        role: ComponentRole::TimerSource,
                        min: 1,
                    },
                ],
            },
        })
}

/// Component class metadata and factory for the AArch64 CPU using the
/// built-in component profile table.
pub fn arm_cpu_class() -> Result<ComponentClass, ComponentError> {
    arm_cpu_class_with_profiles(ArmProfileTable::builtin())
}

/// Component class metadata and factory for the AArch64 CPU with a
/// component-owned profile table.
pub fn arm_cpu_class_with_profiles(
    profiles: ArmProfileTable,
) -> Result<ComponentClass, ComponentError> {
    let profiles = Arc::new(profiles);
    let descriptors = profiles.descriptors();
    let validate_profiles = Arc::clone(&profiles);
    let describer_profiles = Arc::clone(&profiles);
    let factory_profiles = Arc::clone(&profiles);
    ComponentClass::builder("rhetsim-cpu-arm", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(arm_boot_behavior())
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
        .config::<ArmCpuConfig>()
        .config_validator(move |value| {
            let _ = ArmCpuConfig::from_json_with_profiles(value, &validate_profiles)?;
            Ok(())
        })
        .unit_factory(move |ctx| {
            let config = ArmCpuConfig::from_json_with_profiles(ctx.config, &factory_profiles)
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

rhetsim_kit::register_component!(arm_cpu_class, ARM_CPU_CLASS_REGISTRATION);
