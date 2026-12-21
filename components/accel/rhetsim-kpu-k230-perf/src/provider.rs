//! Model-provider registration for the independent KPU performance model.

use crate::timing::KpuTiming;
use crate::KpuPerf;
use rhetsim_kit::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::unit::Unit;
use rhetsim_kit::{
    ComponentBuildCtx, ComponentError, ComponentFactory, ConfidenceLevel, ModelDesc, ModelEvidence,
    ModelGuarantees, ModelProvider, ModelTolerance, UnitFactory,
};
use rhetsim_kpu_k230_model_api::{KpuConfig, KIND, KPU_METRICS};
use std::sync::Arc;

/// Map the selected model fidelity onto the scheduler timing kind.
fn timing_kind_for(level: FidelityLevel) -> TimingKind {
    match level {
        FidelityLevel::Functional => TimingKind::Untimed,
        FidelityLevel::Analytical | FidelityLevel::Loose => TimingKind::Loose,
        FidelityLevel::Approximate | FidelityLevel::CycleAccurate => TimingKind::CycleAccurate,
    }
}

fn build_kpu_perf(ctx: &ComponentBuildCtx<'_>, level: FidelityLevel) -> RhetResult<Box<dyn Unit>> {
    let config = ctx.config::<KpuConfig>()?;
    let base = config.base.unwrap_or(0x8040_0000);
    let initiator = config.initiator_id.unwrap_or(2);
    let timing = KpuTiming::for_fidelity(level)
        .ok_or_else(|| {
            RhetError::InvalidConfig(format!(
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
        timing_kind_for(level),
    );
    kpu.set_initiator(initiator);
    kpu.set_trace(ctx.trace("rhetsim-kpu-k230"));
    Ok(Box::new(kpu))
}

/// Model provider plugged into the IP class crate's `rhetsim-kpu-k230`.
pub fn kpu_model_provider() -> Result<ModelProvider, ComponentError> {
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
                    "KPU resource accounting: MAC issue/SRAM/DDR bounds and queue backpressure, compute and memory serialized as a conservative upper bound; defaults are architectural assumptions, not calibrated"
                }
                _ => "KPU resource accounting: MAC issue/SRAM/DDR bounds and queue backpressure, compute and memory overlapped; defaults are architectural assumptions, not calibrated",
            };
            let evidence = ModelEvidence::analytical(method)
                .reference("components/accel/rhetsim-kpu-k230-model-api/src/timing.rs (KpuTiming)")
                .confidence(ConfidenceLevel::Low, None);
            let model = ModelDesc::new(name, level)
                .guarantees(ModelGuarantees::EVENT_TIMED)
                .metrics(KPU_METRICS)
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
                Arc::new(move |ctx: &ComponentBuildCtx<'_>| build_kpu_perf(ctx, level));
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
