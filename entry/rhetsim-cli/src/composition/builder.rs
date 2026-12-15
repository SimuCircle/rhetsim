//! Platform builder wrapper: resolve the component catalog and delegate to
//! the generic manifest-to-platform realization in `rhetsim-control`.

use crate::composition::catalog::catalog_and_registry;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::time::TimelineHandle;
use rhetsim_manifest::ManifestDocument;
use std::path::Path;

pub(crate) fn build_platform(
    document: &ManifestDocument,
    manifest_dir: &Path,
    checker_mode: CheckerMode,
    timeline: Option<TimelineHandle>,
) -> Result<rhetsim_control::execute::BuiltPlatform, String> {
    let (catalog, registry) = catalog_and_registry()?;
    rhetsim_control::execute::build_platform(
        document,
        manifest_dir,
        checker_mode,
        timeline,
        catalog,
        registry,
    )
}
