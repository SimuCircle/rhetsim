//! Independent K230 KPU L1 performance model.
//!
//! The functional and performance KPU models share the job trace, count-only
//! replay analysis, analytical timing and report model in
//! `rhetsim-kpu-k230-model-api`. The functional model records a
//! [`KpuJobTrace`] for every completed job in production; the replay tracks
//! scalar and configuration state, derives MAC/element/L2/DDR work from the
//! configuration, and never executes the functional conv/PDP/MFU math.
//!
//! The replay is cross-checked against the functional model: its dynamic
//! instruction count must equal the traced functional step count.  A mismatch
//! fails the analysis instead of silently reporting numbers from a divergent
//! model. This crate owns the delayed-completion performance device and its
//! model-provider registration.

pub mod device;
pub mod provider;

pub use rhetsim_kpu_k230_model_api::analyze::{
    self, analyze, replay_job, Analysis, AnalyzeError, JobReplay, KpuJobTrace,
};
pub use rhetsim_kpu_k230_model_api::report;
pub use rhetsim_kpu_k230_model_api::timing;
pub use rhetsim_kpu_k230_model_api::work_counters;

pub use device::{KpuPerf, PerfSnapshot};
pub use provider::kpu_model_provider;
pub use rhetsim_kpu_k230_model_api::{KpuConfig, KIND, KPU_METRICS};
pub use work_counters::{KpuInstructionCounts, KpuWorkCounters};

rhetsim_kit::register_model_provider!(
    provider::kpu_model_provider,
    KPU_MODEL_PROVIDER_REGISTRATION
);
