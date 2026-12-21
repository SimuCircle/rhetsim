//! GICv3 interrupt controller (Distributor + Redistributor + CPU Interface)
pub mod gicc;
pub mod gicd;
pub mod gicr;
pub mod gicv3;
pub mod system_desc;

pub use gicv3::Gicv3;

use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::system_desc::SystemDescriptionBehavior;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

/// Typed manifest configuration for the GICv3.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_gicv3_config")]
pub struct Gicv3Config {
    /// Number of redistributor frames / PEs.
    #[serde(default = "default_num_cpus")]
    pub num_cpus: usize,
    /// Number of SPIs (INTIDs 32..32+num_irqs).
    #[serde(default = "default_num_irqs")]
    pub num_irqs: usize,
    /// Distributor base address.
    #[serde(default = "default_base")]
    pub base: u64,
}

fn default_num_cpus() -> usize {
    1
}

fn default_num_irqs() -> usize {
    64
}

fn default_base() -> u64 {
    0x0800_0000
}

fn validate_gicv3_config(config: &Gicv3Config) -> Result<(), String> {
    if config.num_cpus == 0 || config.num_cpus > 256 {
        return Err(format!(
            "GICv3 num_cpus {} is outside 1..=256",
            config.num_cpus
        ));
    }
    if config.num_irqs > gicd::MAX_SPIS {
        return Err(format!(
            "GICv3 num_irqs {} is outside 0..={}",
            config.num_irqs,
            gicd::MAX_SPIS
        ));
    }
    let size = gicv3::GICD_SIZE + config.num_cpus as u64 * 0x20000;
    if config.base > u64::MAX - size {
        return Err(format!(
            "GICv3 base {:#x} overflows the address space",
            config.base
        ));
    }
    Ok(())
}

/// Component class metadata and factory for the GICv3.
pub fn gicv3_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-intc-gicv3", ComponentCategory::InterruptController)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            ComponentBehavior::new().with_system_description(SystemDescriptionBehavior {
                formats: system_desc::behavior_formats(),
                interrupt_spec: Some(rhetsim_kit::system_desc::InterruptSpecEncoding::ArmGicV3),
            }),
        )
        .unit_caps::<Gicv3>()
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::IrqSink,
            ComponentRole::IrqProvider,
            ComponentRole::TimerSource,
            ComponentRole::SystemDescriber,
        ])
        .config::<Gicv3Config>()
        .system_describer(system_desc::describer)
        .unit_factory(|ctx| {
            let config = ctx.config::<Gicv3Config>()?;
            Ok(Box::new(Gicv3::try_new(
                ctx.id.as_str(),
                config.num_cpus,
                config.num_irqs,
                config.base,
            )?))
        })
        .build()
}

rhetsim_kit::register_component!(gicv3_class, GICV3_CLASS_REGISTRATION);
