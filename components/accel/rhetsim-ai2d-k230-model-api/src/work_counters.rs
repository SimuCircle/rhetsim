//! AI2D work counters shared by the functional and performance models.
//!
//! The functional model counts the rows/pixels it actually reads and writes;
//! [`measure`] derives the same quantities from the decoded window with
//! [`crate::job::plan_tile`].  The cross-model gate compares the two.

use crate::job::{plan_tile, TileConfig};

/// Work performed by one or more AI2D tile jobs.
///
/// A job is one register-window trigger (one tile).  `jobs` is the number of
/// completed tiles; the remaining fields are the content and padding work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ai2dWorkCounters {
    /// Completed tile jobs.
    pub jobs: u64,
    /// Content pixels written (`channels * tile_w * tile_h`).
    pub output_pixels: u64,
    /// Constant-padding pixels written by the first/last tile row.
    pub pad_pixels: u64,
    /// Bilinear taps evaluated (four per content pixel).
    pub taps: u64,
    /// Source bytes read from DDR (two rows of `span` per output row).
    pub src_bytes: u64,
    /// Destination bytes written (content and padding).
    pub dst_bytes: u64,
    /// Source row read transactions.
    pub dma_reads: u64,
    /// Destination row write transactions.
    pub dma_writes: u64,
}

impl Ai2dWorkCounters {
    /// Content plus padding pixels.
    pub fn pixels(&self) -> u64 {
        self.output_pixels.saturating_add(self.pad_pixels)
    }

    /// Source plus destination bytes.
    pub fn bytes(&self) -> u64 {
        self.src_bytes.saturating_add(self.dst_bytes)
    }

    /// Read plus write transactions.
    pub fn dma_ops(&self) -> u64 {
        self.dma_reads.saturating_add(self.dma_writes)
    }

    /// Saturating field-wise accumulation.
    pub fn accumulate(&mut self, other: &Ai2dWorkCounters) {
        self.jobs = self.jobs.saturating_add(other.jobs);
        self.output_pixels = self.output_pixels.saturating_add(other.output_pixels);
        self.pad_pixels = self.pad_pixels.saturating_add(other.pad_pixels);
        self.taps = self.taps.saturating_add(other.taps);
        self.src_bytes = self.src_bytes.saturating_add(other.src_bytes);
        self.dst_bytes = self.dst_bytes.saturating_add(other.dst_bytes);
        self.dma_reads = self.dma_reads.saturating_add(other.dma_reads);
        self.dma_writes = self.dma_writes.saturating_add(other.dma_writes);
    }
}

/// Derive one tile's work analytically from its decoded configuration.
///
/// The functional [`crate::job::execute`] counts the same quantities in its
/// loops; the two must agree for every supported window.
pub fn measure(cfg: &TileConfig) -> Ai2dWorkCounters {
    let plan = plan_tile(cfg);
    let channels = cfg.channels as u64;
    let tile_w = cfg.tile_w as u64;
    let tile_h = cfg.tile_h as u64;
    let output_pixels = channels.saturating_mul(tile_w).saturating_mul(tile_h);
    let pad_rows = (plan.top_rows.saturating_add(plan.bottom_rows)) as u64;
    let pad_pixels = channels.saturating_mul(pad_rows).saturating_mul(tile_w);
    let src_bytes = channels
        .saturating_mul(tile_h)
        .saturating_mul(2)
        .saturating_mul(plan.span as u64);
    let dst_bytes = output_pixels.saturating_add(pad_pixels);
    let taps = output_pixels.saturating_mul(4);
    let dma_reads = channels.saturating_mul(tile_h).saturating_mul(2);
    let dma_writes = channels.saturating_mul(tile_h.saturating_add(pad_rows));
    Ai2dWorkCounters {
        jobs: 1,
        output_pixels,
        pad_pixels,
        taps,
        src_bytes,
        dst_bytes,
        dma_reads,
        dma_writes,
    }
}
