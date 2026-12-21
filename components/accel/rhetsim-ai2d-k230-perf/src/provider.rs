//! Model-provider registration for the independent AI2D performance model.

use crate::timing::Ai2dTiming;
use crate::Ai2dPerf;
use rhetsim_ai2d_k230_model_api::metrics::AI2D_METRICS;
use rhetsim_ai2d_k230_model_api::{Ai2dConfig, KIND};
use rhetsim_kit::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::unit::Unit;
use rhetsim_kit::{
    ComponentBuildCtx, ComponentError, ComponentFactory, ConfidenceLevel, ModelDesc, ModelEvidence,
    ModelGuarantees, ModelProvider, ModelTolerance, UnitFactory,
};
use std::sync::Arc;

/// Map the selected model fidelity onto the scheduler timing kind.
fn timing_kind_for(level: FidelityLevel) -> TimingKind {
    match level {
        FidelityLevel::Functional => TimingKind::Untimed,
        FidelityLevel::Analytical | FidelityLevel::Loose => TimingKind::Loose,
        FidelityLevel::Approximate | FidelityLevel::CycleAccurate => TimingKind::CycleAccurate,
    }
}

fn build_ai2d_perf(ctx: &ComponentBuildCtx<'_>, level: FidelityLevel) -> RhetResult<Box<dyn Unit>> {
    let config = ctx.config::<Ai2dConfig>()?;
    let base = config.base.unwrap_or(0x8040_0C00);
    let initiator = config.initiator_id.unwrap_or(3);
    let timing = Ai2dTiming::for_fidelity(level)
        .ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AI2D has no timing model for fidelity '{}'",
                level.name()
            ))
        })?
        .with_config(ctx.config);
    let mut ai2d = Ai2dPerf::with_clock(
        ctx.id.as_str(),
        base,
        timing,
        ctx.clock(),
        100,
        timing_kind_for(level),
    );
    ai2d.set_initiator(initiator);
    ai2d.set_trace(ctx.trace("rhetsim-k230-ai2d"));
    Ok(Box::new(ai2d))
}

/// Model provider plugged into the IP class crate's `rhetsim-k230-ai2d`.
pub fn ai2d_model_provider() -> Result<ModelProvider, ComponentError> {
    let levels = [
        ("performance-analytical", FidelityLevel::Analytical),
        ("performance", FidelityLevel::Loose),
        ("performance-accurate", FidelityLevel::Approximate),
    ];
    let entries = levels
        .into_iter()
        .map(|(name, level)| {
            let method = match level {
                FidelityLevel::Approximate | FidelityLevel::CycleAccurate => {
                    "AI2D resource accounting: pixel issue/line-buffer/DMA bounds, compute and memory serialized as a conservative upper bound; defaults are architectural assumptions, not calibrated"
                }
                _ => "AI2D resource accounting: pixel issue/line-buffer/DMA bounds, compute and memory overlapped; defaults are architectural assumptions, not calibrated",
            };
            let evidence = ModelEvidence::analytical(method)
                .reference("components/accel/rhetsim-ai2d-k230-perf/src/timing.rs (Ai2dTiming)")
                .confidence(ConfidenceLevel::Low, None);
            let model = ModelDesc::new(name, level)
                .guarantees(ModelGuarantees::EVENT_TIMED)
                .metrics(AI2D_METRICS)
                .evidence(evidence);
            let model = match level {
                FidelityLevel::Loose => model.tolerance(ModelTolerance::new(
                    "last_duration_ns",
                    "performance-analytical",
                    0,
                    0,
                )),
                FidelityLevel::Approximate | FidelityLevel::CycleAccurate => {
                    model.tolerance(ModelTolerance::new(
                        "last_duration_ns",
                        "performance",
                        100,
                        0,
                    ))
                }
                _ => model,
            };
            let factory: UnitFactory =
                Arc::new(move |ctx: &ComponentBuildCtx<'_>| build_ai2d_perf(ctx, level));
            (model, ComponentFactory::Unit(factory))
        })
        .collect();
    Ok(ModelProvider {
        kind: KIND,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_kind_tracks_fidelity() {
        assert_eq!(
            timing_kind_for(FidelityLevel::Functional),
            TimingKind::Untimed
        );
        assert_eq!(
            timing_kind_for(FidelityLevel::Analytical),
            TimingKind::Loose
        );
        assert_eq!(timing_kind_for(FidelityLevel::Loose), TimingKind::Loose);
        assert_eq!(
            timing_kind_for(FidelityLevel::Approximate),
            TimingKind::CycleAccurate
        );
        assert_eq!(
            timing_kind_for(FidelityLevel::CycleAccurate),
            TimingKind::CycleAccurate
        );
    }
}
