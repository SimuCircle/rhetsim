//! Independent K230 AI2D L1 performance model.
//!
//! The functional AI2D model executes each tile and writes the resized
//! output; this crate owns the count-only side. It decodes the same 36-word
//! register window, derives the tile work without touching guest memory, and
//! turns that work into an integer-nanosecond timing breakdown.
//!
//! The performance model is cross-checked against the functional executor:
//! both use the shared decoded geometry, and the functional loops count the
//! rows, pixels and bytes they actually move. The delayed-completion device
//! and the deterministic report build on these modules.

pub mod device;
pub mod prepare;
pub mod provider;
pub mod report;

pub use device::{Ai2dPerf, PerfSnapshot};
pub use prepare::{prepare, Ai2dWorkCounters, PreparedJob};
pub use provider::ai2d_model_provider;
pub use rhetsim_ai2d_k230_model_api::metrics::AI2D_METRICS;
pub use rhetsim_ai2d_k230_model_api::timing;
pub use rhetsim_ai2d_k230_model_api::{Ai2dConfig, Ai2dTiming, Ai2dTimingBreakdown, KIND};

rhetsim_kit::register_model_provider!(
    provider::ai2d_model_provider,
    AI2D_MODEL_PROVIDER_REGISTRATION
);
