//! Model-provider registration for the independent KPU performance model.

use crate::timing::KpuTiming;
use crate::KpuPerf;
use rhetsim_component::rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::unit::Unit;
use rhetsim_component::{
    ComponentBuildCtx, ComponentError, ComponentFactory, ModelDesc, ModelGuarantees, ModelProvider,
    UnitFactory,
};
use rhetsim_kpu_model_api::{KpuConfig, KIND, KPU_METRICS};
use std::sync::Arc;

fn build_kpu_perf(ctx: &ComponentBuildCtx<'_>, level: FidelityLevel) -> OmniResult<Box<dyn Unit>> {
    let config = ctx.config::<KpuConfig>()?;
    let base = config.base.unwrap_or(0x8040_0000);
    let initiator = config.initiator_id.unwrap_or(2);
    let timing = KpuTiming::for_fidelity(level)
        .ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "KPU has no timing model for fidelity '{}'",
                level.name()
            ))
        })?
        .with_config(ctx.config);
    let mut kpu = KpuPerf::with_clock(
        ctx.id.as_str(),
        base,
        timing,
        ctx.clock(),
        100,
        TimingKind::Loose,
    );
    kpu.set_initiator(initiator);
    Ok(Box::new(kpu))
}

/// Model provider plugged into the IP class crate's `rhetsim-accel-kpu`.
pub fn kpu_model_provider() -> Result<ModelProvider, ComponentError> {
    let levels = [
        ("performance-analytical", FidelityLevel::Analytical),
        ("performance", FidelityLevel::Loose),
        ("performance-accurate", FidelityLevel::Approximate),
    ];
    let entries = levels
        .into_iter()
        .map(|(name, level)| {
            let model = ModelDesc::new(name, level)
                .guarantees(ModelGuarantees::EVENT_TIMED)
                .metrics(KPU_METRICS);
            let factory: UnitFactory =
                Arc::new(move |ctx: &ComponentBuildCtx<'_>| build_kpu_perf(ctx, level));
            (model, ComponentFactory::Unit(factory))
        })
        .collect();
    Ok(ModelProvider {
        kind: KIND,
        entries,
    })
}
