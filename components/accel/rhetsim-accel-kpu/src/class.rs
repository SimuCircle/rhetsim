//! Component class for the K230 KPU.
//!
//! The functional model and its class metadata live in this IP class crate;
//! performance models plug in through the model-provider contract.

use crate::Kpu;
use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_kit::rhetsim_core::error::OmniResult;
use rhetsim_kit::rhetsim_core::unit::{Unit, UnitCaps};
use rhetsim_kit::{
    ComponentBuildCtx, ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc,
    ModelGuarantees,
};
use rhetsim_kpu_model_api::{KpuConfig, KIND, KPU_METRICS};

fn build_kpu(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let config = ctx.config::<KpuConfig>()?;
    let base = config.base.unwrap_or(0x8040_0000);
    let initiator = config.initiator_id.unwrap_or(2);
    let mut kpu = Kpu::new(ctx.id.as_str(), base);
    kpu.set_initiator(initiator);
    kpu.set_trace(ctx.trace("rhetsim-accel-kpu"));
    Ok(Box::new(kpu))
}

/// Component class for the KPU (functional base model).
pub fn kpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Accelerator)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_model_family("kpu"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)
            .metrics(KPU_METRICS)])
        .config::<KpuConfig>()
        .unit_factory(build_kpu)
        .build()
}
