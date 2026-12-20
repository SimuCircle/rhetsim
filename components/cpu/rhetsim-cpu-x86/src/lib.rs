//! x86 CPU component

/// Default Linux command line for a bzImage boot.
pub const DEFAULT_BZIMAGE_CMDLINE: &str =
    "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr";
/// I/O port used by test payloads to request a clean exit.
pub const DEBUG_EXIT_PORT: u16 = 0xf4;

#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod acpi;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod bzimage;
mod config;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod console;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
mod devices;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod fwcfg;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod kvm;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod manifest;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub mod uart;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub use config::X86CpuConfig;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub use console::ConsoleFilter;
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub use kvm::{
    long_mode_reserved_start, CpuMode, KvmCpu, COM1_PORT, GDT_ADDR, GDT_SIZE,
    LONG_MODE_PAGE_TABLES_SIZE,
};
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub use manifest::{boot_boots_linux, create as create_unit};

fn kvm_model() -> rhetsim_kit::class::ModelDesc {
    use rhetsim_kit::backend::timing::FidelityLevel;
    use rhetsim_kit::class::{ModelDesc, ModelGuarantees};
    ModelDesc::new("kvm", FidelityLevel::Functional).guarantees(ModelGuarantees {
        deterministic: false,
        ..ModelGuarantees::FUNCTIONAL
    })
}

/// Default companion units materialized alongside an x86 machine core in
/// author manifests (the generic expander substitutes `$self` with the CPU
/// unit id).
fn x86_companions() -> Vec<rhetsim_kit::behavior::CompanionUnit> {
    use rhetsim_kit::behavior::{CompanionUnit, SELF_UNIT_PLACEHOLDER};
    let host = SELF_UNIT_PLACEHOLDER;
    vec![
        CompanionUnit {
            id: "kvm-service0".to_string(),
            kind: "rhetsim-x86-kvm-service".to_string(),
            config: serde_json::json!({"host": host, "irqchip": true, "pit": true}),
        },
        CompanionUnit {
            id: "pci0".to_string(),
            kind: "rhetsim-bus-pci".to_string(),
            config: serde_json::json!({
                "host": host,
                "ecam_base": 0xE000_0000u64,
                "ecam_size": 0x0100_0000u64,
                "x86_lpc": true,
            }),
        },
        CompanionUnit {
            id: "pm-timer0".to_string(),
            kind: "rhetsim-x86-pm-timer".to_string(),
            config: serde_json::json!({"host": host}),
        },
        CompanionUnit {
            id: "smi0".to_string(),
            kind: "rhetsim-x86-smi".to_string(),
            config: serde_json::json!({"host": host}),
        },
        CompanionUnit {
            id: "s5".to_string(),
            kind: "rhetsim-x86-s5".to_string(),
            config: serde_json::json!({"host": host}),
        },
        CompanionUnit {
            id: "com1".to_string(),
            kind: "rhetsim-x86-com1".to_string(),
            config: serde_json::json!({"host": host, "base": 0x3f8u16, "irq": 4u32}),
        },
        CompanionUnit {
            id: "cmos0".to_string(),
            kind: "rhetsim-x86-cmos".to_string(),
            config: serde_json::json!({"host": host}),
        },
        CompanionUnit {
            id: "reset0".to_string(),
            kind: "rhetsim-x86-reset".to_string(),
            config: serde_json::json!({"host": host}),
        },
        CompanionUnit {
            id: "fw-cfg0".to_string(),
            kind: "rhetsim-x86-fw-cfg".to_string(),
            config: serde_json::json!({"host": host}),
        },
    ]
}

/// x86 boot assets: firmware and kernel are both optional entry images
/// (either one may boot the machine core).
fn x86_behavior() -> rhetsim_kit::behavior::ComponentBehavior {
    use rhetsim_kit::behavior::{
        AssetRequirement, BootBehavior, BootRequirements, ComponentBehavior,
    };
    use rhetsim_kit::boot::AssetKind;
    ComponentBehavior::new()
        .with_companions(x86_companions())
        .with_system_description(rhetsim_kit::system_desc::SystemDescriptionBehavior {
            formats: vec![rhetsim_kit::system_desc::SystemDescFormat::Acpi],
            interrupt_spec: None,
        })
        .with_boot(BootBehavior {
            description: Some(rhetsim_kit::system_desc::SystemDescriptionRequirement {
                format: rhetsim_kit::system_desc::SystemDescFormat::Acpi,
            }),
            requirements: BootRequirements {
                assets: vec![
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::FIRMWARE),
                        required: false,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::KERNEL),
                        required: false,
                    },
                    AssetRequirement {
                        kind: AssetKind::new(AssetKind::INITRD),
                        required: false,
                    },
                ],
                services: Vec::new(),
            },
        })
}

/// Platform describer factory for the x86 CPU: ACPI tables for `harts` vCPUs.
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
fn x86_system_describer(
    unit: &rhetsim_kit::system_desc::SystemDescUnit,
) -> rhetsim_kit::error::OmniResult<Box<dyn rhetsim_kit::system_desc::SystemDescriber>> {
    let value = if unit.config.is_null() {
        serde_json::json!({})
    } else {
        unit.config.clone()
    };
    let config: crate::config::X86CpuConfig = serde_json::from_value(value).map_err(|error| {
        rhetsim_kit::error::OmniError::InvalidConfig(format!(
            "x86 CPU '{}': invalid config: {error}",
            unit.id
        ))
    })?;
    Ok(Box::new(acpi::AcpiDescriber::new(config.harts, None)))
}

/// Component class for the x86 KVM CPU.
#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
pub fn x86_class() -> Result<rhetsim_kit::class::ComponentClass, rhetsim_kit::class::ComponentError>
{
    use rhetsim_kit::backend::timing::FidelityLevel;
    use rhetsim_kit::class::{ComponentCategory, ComponentClass, ComponentRole};
    use rhetsim_kit::unit::UnitCaps;
    ComponentClass::builder("rhetsim-cpu-x86", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(x86_behavior())
        .caps(UnitCaps::EXECUTABLE | UnitCaps::IRQ_SINK)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::IrqSink,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(x86_system_describer)
        .config::<crate::config::X86CpuConfig>()
        .config_validator(crate::config::validate_config_value)
        .fidelities(&[FidelityLevel::Functional])
        .models(&[kvm_model()])
        .unit_factory(manifest::create)
        .boots_linux(manifest::boot_boots_linux)
        .build()
}

/// Fallback class for hosts without KVM support: the kind stays visible to
/// manifests, but realization reports why it cannot run.
#[cfg(not(all(feature = "kvm", target_arch = "x86_64")))]
pub fn x86_class() -> Result<rhetsim_kit::class::ComponentClass, rhetsim_kit::class::ComponentError>
{
    use rhetsim_kit::backend::timing::FidelityLevel;
    use rhetsim_kit::class::{ComponentCategory, ComponentClass, ComponentRole};
    use rhetsim_kit::error::OmniError;
    use rhetsim_kit::unit::UnitCaps;
    ComponentClass::builder("rhetsim-cpu-x86", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(x86_behavior())
        .caps(UnitCaps::EXECUTABLE | UnitCaps::IRQ_SINK)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::IrqSink,
        ])
        .config::<crate::config::X86CpuConfig>()
        .config_validator(crate::config::validate_config_value)
        .fidelities(&[FidelityLevel::Functional])
        .models(&[kvm_model()])
        .unit_factory(|_ctx| {
            Err(OmniError::NotSupported(
                "x86 KVM requires an x86_64 host with the kvm feature",
            ))
        })
        .build()
}

rhetsim_kit::register_component!(x86_class, X86_CLASS_REGISTRATION);
