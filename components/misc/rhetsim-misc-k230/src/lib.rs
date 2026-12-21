//! K230 low-speed glue: GPIO banks and the CMU/RMU/SYSCTL register file.
//!
//! Both blocks are functional register files.  The camera path only needs
//! reads to return the last write (or a plausible constant) and resets to be
//! accepted; GPIO output pins also read back through `DATA_INPUT`.

pub mod gpio;
pub mod regs;
pub mod sysctl;

pub use gpio::K230Gpio;
pub use regs::K230Regs;
pub use sysctl::K230Sysctl;

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{ComponentClassBuilder, ModelDesc};
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

/// Typed manifest configuration for the K230 GPIO bank.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct GpioConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

/// Typed manifest configuration for the K230 CMU/RMU/SYSCTL block.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct SysctlConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

/// Typed manifest configuration for a generic K230 register window.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_regs_config")]
pub struct K230RegsConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// Window size in bytes (defaults to 4 KiB).
    #[serde(default)]
    pub size: Option<u64>,
    /// Latch writes and read them back (defaults to false).
    #[serde(default)]
    pub readback: Option<bool>,
}

fn validate_regs_config(config: &K230RegsConfig) -> Result<(), String> {
    if matches!(config.size, Some(0)) {
        return Err("register window size must be greater than 0".to_string());
    }
    Ok(())
}

fn functional_class(
    kind: &str,
    category: ComponentCategory,
    roles: &[ComponentRole],
) -> ComponentClassBuilder {
    ComponentClass::builder(kind, category)
        .version(env!("CARGO_PKG_VERSION"))
        .roles(roles)
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
}

/// Component class metadata and factory for the K230 GPIO bank.
pub fn gpio_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-io-gpio-k230",
        ComponentCategory::Io,
        &[ComponentRole::MmioDevice],
    )
    .unit_caps::<K230Gpio>()
    .config::<GpioConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<GpioConfig>()?;
        let base = config.base.unwrap_or(0x9140_B000);
        Ok(Box::new(K230Gpio::new(ctx.id.as_str(), base)))
    })
    .build()
}

rhetsim_kit::register_component!(gpio_class, K230_GPIO_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 SYSCTL register file.
pub fn sysctl_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-misc-k230-sysctl",
        ComponentCategory::Misc,
        &[ComponentRole::MmioDevice],
    )
    .unit_caps::<K230Sysctl>()
    .config::<SysctlConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<SysctlConfig>()?;
        let base = config.base.unwrap_or(0x9110_0000);
        Ok(Box::new(K230Sysctl::new(ctx.id.as_str(), base)))
    })
    .build()
}

rhetsim_kit::register_component!(sysctl_class, K230_SYSCTL_CLASS_REGISTRATION);

/// Component class metadata and factory for the generic K230 register window.
pub fn regs_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-misc-k230-regs",
        ComponentCategory::Misc,
        &[ComponentRole::MmioDevice],
    )
    .unit_caps::<K230Regs>()
    .config::<K230RegsConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<K230RegsConfig>()?;
        let base = config.base.unwrap_or(0);
        let size = config.size.unwrap_or(0x1000);
        let readback = config.readback.unwrap_or(false);
        Ok(Box::new(K230Regs::new(
            ctx.id.as_str(),
            base,
            size,
            readback,
        )))
    })
    .build()
}

rhetsim_kit::register_component!(regs_class, K230_REGS_CLASS_REGISTRATION);
