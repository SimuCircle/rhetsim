//! Free-running scope assembly for the boot platform.
//!
//! This entry-owned adapter extracts realized executable units through the
//! catalog `Executable` role, applies generic machine-core tuning through the
//! `MachineCoreControl` contract (JIT switch, direct DRAM, big-core handoff,
//! local core view) and hands plain `Box<dyn Unit>` values to the shared
//! `rhetsim-control` scope/lifecycle builders. Scope assembly, hart
//! conversion and power lifecycle live in control/foundation.

use super::*;

mod children;
mod domain;
mod lifecycle;
mod root;
mod runner;
mod sink;

pub(super) fn attach_boot(
    built: &mut BuiltPlatform,
    expanded: &ExpandedManifest,
    prep: &Arc<PreparedBoot>,
    buffers: &Arc<Mutex<OutputBuffers>>,
    shared: &Arc<Mutex<BootShared>>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> Result<(), String> {
    runner::attach_boot(built, expanded, prep, buffers, shared, timeline)
}
