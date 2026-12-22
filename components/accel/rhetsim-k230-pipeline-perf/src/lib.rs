//! K230 AI2D -> KPU pipeline performance report.
//!
//! This model crate depends only on the two model API crates and registers the
//! [`PipelineComposer`] through the component profile-composer registry, so
//! `rhetsim-builtin` only links the crate and aggregates registered composers.

pub mod composer;
pub mod pipeline;

pub use composer::PipelineComposer;
pub use pipeline::*;
