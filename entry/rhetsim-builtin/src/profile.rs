//! Built-in profile-level report composers.
//!
//! A composer combines the detached snapshots of several component profile
//! hooks into a deterministic profile report. The component hook contract
//! lives in `rhetsim-core::profile`; this crate owns the built-in K230
//! AI2D -> KPU pipeline composition because it links both performance models.

use rhetsim_core::profile::CompositeReportRequest;
use rhetsim_kit::profile::ProfileComposer;
use std::any::Any;
use std::path::Path;

/// Composes the K230 AI2D -> KPU pipeline report.
pub struct PipelineComposer;

fn pipeline_composer() -> &'static dyn ProfileComposer {
    &PipelineComposer
}

rhetsim_kit::register_profile_composer!(pipeline_composer, PIPELINE_COMPOSER_REGISTRATION);

fn downcast<T: 'static>(value: Option<&Box<dyn Any + Send + Sync>>) -> Option<&T> {
    value.and_then(|value| value.downcast_ref::<T>())
}

fn parse_config(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or(serde_json::Value::Null)
}

impl ProfileComposer for PipelineComposer {
    fn profile_key(&self) -> &'static str {
        "pipeline"
    }

    fn write_report(&self, request: &CompositeReportRequest<'_>) -> Result<String, String> {
        let mut kpu = None;
        let mut ai2d = None;
        let mut kpu_config = "null".to_string();
        let mut ai2d_config = "null".to_string();
        for stage in request.stages {
            match stage.key {
                "kpu" => {
                    kpu = downcast::<rhetsim_kpu_k230_perf::PerfSnapshot>(stage.snapshot.as_ref());
                    kpu_config = stage.config_json.clone();
                }
                "ai2d" => {
                    ai2d =
                        downcast::<rhetsim_ai2d_k230_perf::PerfSnapshot>(stage.snapshot.as_ref());
                    ai2d_config = stage.config_json.clone();
                }
                _ => {}
            }
        }
        let (Some(kpu), Some(ai2d)) = (kpu, ai2d) else {
            return Err(format!(
                "--pipeline-perf-report requires both performance devices (kpu={}, ai2d={})",
                if kpu.is_some() {
                    "performance"
                } else {
                    "functional/missing"
                },
                if ai2d.is_some() {
                    "performance"
                } else {
                    "functional/missing"
                }
            ));
        };
        let kpu_config = parse_config(&kpu_config);
        let ai2d_config = parse_config(&ai2d_config);
        let inputs = crate::pipeline::Inputs {
            label: request.label,
            frames: request.frames,
            kpu_config: &kpu_config,
            ai2d_config: &ai2d_config,
            kpu,
            ai2d,
        };
        let summary =
            crate::pipeline::write_report(Path::new(request.dir), &inputs).map_err(|error| {
                format!(
                    "{}: failed to write the pipeline perf report: {error}",
                    request.profile_name
                )
            })?;
        Ok(format!(
            "model=performance frames={} ai2d_jobs={} kpu_jobs={} balanced_ns={} accurate_ns={} \
             balanced_fps_milli={} accurate_fps_milli={} balanced_overlapped_ns={} \
             accurate_overlapped_ns={}",
            summary.frames,
            summary.ai2d_jobs,
            summary.kpu_jobs,
            summary.balanced_ns,
            summary.accurate_ns,
            summary.balanced_fps_milli,
            summary.accurate_fps_milli,
            summary.balanced_overlapped_ns,
            summary.accurate_overlapped_ns
        ))
    }
}

/// Profile-level report composers contributed by linked components.
pub fn profile_composers() -> Vec<&'static dyn ProfileComposer> {
    let mut composers: Vec<_> = rhetsim_kit::profile::PROFILE_COMPOSERS
        .iter()
        .map(|factory| factory())
        .collect();
    composers.sort_by_key(|composer| composer.profile_key());
    composers
}
