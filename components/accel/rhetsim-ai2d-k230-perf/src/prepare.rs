//! Count-only AI2D job preparation.
//!
//! The device snapshot is the 36-word register window; decoding it and
//! deriving the tile work never touches guest memory.

pub use rhetsim_ai2d_k230_model_api::Ai2dWorkCounters;

/// A decoded tile ready for the delayed-completion device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedJob {
    /// Analytic work for this tile.
    pub work: Ai2dWorkCounters,
    /// `cmd_id` suppresses the completion IRQ (KPU-driver poll path).
    pub cmd_id: bool,
    /// Intermediate tiles of a runtime batch mask the completion IRQ.
    pub intr_mask: bool,
}

/// Decode a register window and derive its work.
pub fn prepare(words: &[u32; 36]) -> Result<PreparedJob, &'static str> {
    let cfg = rhetsim_ai2d_k230_model_api::decode(words)?;
    Ok(PreparedJob {
        work: rhetsim_ai2d_k230_model_api::measure(&cfg),
        cmd_id: cfg.cmd_id,
        intr_mask: cfg.intr_mask,
    })
}
