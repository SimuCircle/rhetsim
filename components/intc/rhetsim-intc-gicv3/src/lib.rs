//! GICv3 interrupt controller (Distributor + Redistributor + CPU Interface)
pub mod gicc;
pub mod gicd;
pub mod gicr;
pub mod gicv3;
pub mod system_desc;

pub use gicv3::Gicv3;

use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::system_desc::SystemDescriptionBehavior;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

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
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SINK)
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::IrqSink,
            ComponentRole::IrqProvider,
            ComponentRole::TimerSource,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(system_desc::describer)
        .unit_factory(|ctx| {
            let num_cpus = ctx
                .config
                .get("num_cpus")
                .and_then(|value| value.as_u64())
                .unwrap_or(1) as usize;
            let num_spis = ctx
                .config
                .get("num_irqs")
                .and_then(|value| value.as_u64())
                .unwrap_or(64) as usize;
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x0800_0000);
            Ok(Box::new(Gicv3::try_new(
                ctx.id.as_str(),
                num_cpus,
                num_spis,
                base,
            )?))
        })
        .build()
}

rhetsim_kit::register_component!(gicv3_class, GICV3_CLASS_REGISTRATION);
