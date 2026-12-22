//! Boot plan: resolve root/child views, assets and reserved child runtimes.

use crate::composition::catalog::catalog;
use rhetsim_manifest::ExpandedManifest;
use std::path::Path;

pub(crate) use rhetsim_realizer::BootPlan;

/// Assemble the platform boot plan through the realizer with the CLI catalog.
pub fn boot_plan<'a>(
    expanded: &'a ExpandedManifest,
    manifest_dir: &Path,
) -> Result<BootPlan<'a>, String> {
    let catalog = catalog().map_err(|error| format!("component catalog: {error}"))?;
    rhetsim_realizer::plan_boot(expanded, manifest_dir, &catalog)
}
