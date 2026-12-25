//! `--timeline <path>` / `--seed <n>`: build, attach and flush E2 timelines.
//!
//! A timeline is opt-in. It records simulated-time events from the scheduler,
//! SyncBus, MTTCG clock, KVM host mapping and the inner SoC bridge. Host-clock
//! observations are marked non-canonical; the canonical digest only covers
//! deterministic simulated-time events, so the same input and seed replay to
//! the same digest.

use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{Timeline, TimelineHandle};
use std::path::PathBuf;
use tracing::{info, warn};

pub(crate) struct TimelineOutput {
    pub handle: TimelineHandle,
    pub path: PathBuf,
}

/// Build a timeline when `--timeline <path>` is given.
pub(crate) fn from_args(
    parsed: &crate::cli::args::ParsedArgs,
) -> Result<Option<TimelineOutput>, crate::cli::CliError> {
    let seed = parsed.opt_num_checked("--seed")?.unwrap_or(0);
    let Some(path) = parsed.str("--timeline") else {
        return Ok(None);
    };
    let handle = Timeline::handle(seed);
    Ok(Some(TimelineOutput {
        handle,
        path: PathBuf::from(path),
    }))
}

/// Write the JSONL timeline and log its summary.
pub(crate) fn finish(output: &TimelineOutput) {
    let timeline = output.handle.lock_or_recover();
    if let Some(parent) = output.path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                warn!(
                    target: "timeline",
                    "could not create timeline directory '{}': {error}",
                    parent.display()
                );
                return;
            }
        }
    }
    match timeline.write_jsonl(&output.path) {
        Ok(()) => {
            let summary = timeline.summary();
            info!(
                target: "timeline",
                "timeline: {} events ({} observed, {} truncated) -> {} (seed={}, digest={:016x}, \
                 span={}..{} ns)",
                summary.events,
                summary.observed,
                summary.truncated,
                output.path.display(),
                timeline.seed(),
                summary.digest,
                summary.start_ns,
                summary.end_ns
            );
        }
        Err(error) => warn!(
            target: "timeline",
            "failed to write timeline '{}': {error}",
            output.path.display()
        ),
    }
}
