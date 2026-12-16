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

use rhetsim_component::rhetsim_core::unit::UnitCaps;
use rhetsim_component::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
pub fn register() {}

/// Component class metadata and factory for the K230 GPIO bank.
pub fn gpio_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-gpio-k230", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x9140_B000);
            Ok(Box::new(K230Gpio::new(ctx.id.as_str(), base)))
        })
        .build()
}

rhetsim_component::register_component!(gpio_class, K230_GPIO_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 SYSCTL register file.
pub fn sysctl_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-misc-k230-sysctl", ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x9110_0000);
            Ok(Box::new(K230Sysctl::new(ctx.id.as_str(), base)))
        })
        .build()
}

rhetsim_component::register_component!(sysctl_class, K230_SYSCTL_CLASS_REGISTRATION);

/// Component class metadata and factory for the generic K230 register window.
pub fn regs_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-misc-k230-regs", ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let size = ctx
                .config
                .get("size")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x1000);
            let readback = ctx
                .config
                .get("readback")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            Ok(Box::new(K230Regs::new(
                ctx.id.as_str(),
                base,
                size,
                readback,
            )))
        })
        .build()
}

rhetsim_component::register_component!(regs_class, K230_REGS_CLASS_REGISTRATION);
