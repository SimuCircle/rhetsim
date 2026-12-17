//! Component class for the K230 AI2D engine.

use crate::Ai2d;
use rhetsim_ai2d_model_api::metrics::AI2D_METRICS;
use rhetsim_ai2d_model_api::{Ai2dConfig, KIND};
use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_kit::rhetsim_core::error::OmniResult;
use rhetsim_kit::rhetsim_core::unit::{Unit, UnitCaps};
use rhetsim_kit::{
    ComponentBuildCtx, ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc,
    ModelGuarantees,
};

fn build_ai2d(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let config = ctx.config::<Ai2dConfig>()?;
    let base = config.base.unwrap_or(0x8040_0C00);
    let initiator = config.initiator_id.unwrap_or(3);
    let mut ai2d = Ai2d::new(ctx.id.as_str(), base);
    ai2d.set_initiator(initiator);
    ai2d.set_trace(ctx.trace("rhetsim-accel-ai2d"));
    Ok(Box::new(ai2d))
}

/// Component class for the AI2D (functional base model).
pub fn ai2d_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Accelerator)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_model_family("ai2d"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)
            .metrics(AI2D_METRICS)])
        .config::<Ai2dConfig>()
        .unit_factory(build_ai2d)
        .build()
}
