//! CK conformance suite for the GPGPU model family.

use rhetsim_component_conformance::Conformance;
use rhetsim_gpgpu_hetero::gpgpu_class;
use rhetsim_kit::sync::MutexExt;

#[test]
fn gpgpu_conformance() {
    Conformance::new(gpgpu_class().expect("GPGPU class"))
        .config(serde_json::json!({}))
        .case("metrics_initial", |platform| {
            let unit = platform.unit("dev0").ok_or("GPGPU unit missing")?;
            let guard = unit.lock_or_recover();
            let source = guard
                .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
                .ok_or("GPGPU lacks MetricsSource")?;
            let samples = source.sample_metrics();
            if let Some(sample) = samples.iter().find(|sample| sample.value != 0) {
                return Err(format!(
                    "initial metric '{}' is {}, expected 0",
                    sample.name, sample.value
                ));
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
