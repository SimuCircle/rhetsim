//! Independent K230 KPU L1 performance model.
//!
//! The functional KPU model only runs jobs and records per-job traces
//! (`KpuJobTrace`): the patched GNNE program, the
//! CPU-visible tensor table and the functional instruction count.  This crate
//! owns a separate, count-only replay of those traces: it tracks scalar and
//! configuration state, derives MAC/element/L2/DDR work from the
//! configuration, and never executes the functional conv/PDP/MFU math.
//!
//! The replay is cross-checked against the functional model: its dynamic
//! instruction count must equal the traced functional step count.  A mismatch
//! fails the analysis instead of silently reporting numbers from a divergent
//! model.
//!
//! `timing` turns the work counters into integer-nanosecond analytical
//! breakdowns and datasheet calibration rows; `report` writes the
//! deterministic JSON+Markdown report.

pub mod analyze;
pub mod device;
pub mod provider;
pub mod report;
pub mod timing;
pub mod work_counters;

pub use analyze::{analyze, replay_job, Analysis, AnalyzeError, JobReplay, KpuJobTrace};
pub use device::{KpuPerf, PerfSnapshot};
pub use provider::kpu_model_provider;
pub use rhetsim_kpu_k230_model_api::{KpuConfig, KIND, KPU_METRICS};
pub use work_counters::{KpuInstructionCounts, KpuWorkCounters};

rhetsim_kit::register_model_provider!(
    provider::kpu_model_provider,
    KPU_MODEL_PROVIDER_REGISTRATION
);
