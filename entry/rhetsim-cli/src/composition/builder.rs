//! Platform builder wrapper: DC-1 adapter plus generic realization.
//!
//! The manifest-to-platform realization lives in `rhetsim-control::execute`;
//! this module keeps the entry-specific DC-1 folding and gate binding.

use crate::composition::adapters::dc1;
use crate::composition::catalog::catalog_and_registry;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::time::TimelineHandle;
use rhetsim_manifest::ManifestDocument;
use std::path::Path;
use tracing::info;

pub(crate) fn build_platform(
    document: &ManifestDocument,
    manifest_dir: &Path,
    checker_mode: CheckerMode,
    timeline: Option<TimelineHandle>,
) -> Result<rhetsim_control::execute::BuiltPlatform, String> {
    let (catalog, registry) = catalog_and_registry()?;
    let (document, dc1) = dc1::fold(document)?;
    let reserved: Vec<_> = dc1
        .as_ref()
        .map(|binding| vec![binding.dpu.clone()])
        .unwrap_or_default();
    let mut built = rhetsim_control::execute::build_platform(
        &document,
        manifest_dir,
        checker_mode,
        timeline,
        catalog,
        registry,
        &reserved,
    )?;

    if let Some(binding) = &dc1 {
        let host = built.platform.unit(&binding.host_unit).ok_or_else(|| {
            format!(
                "DC-1 host unit '{}' is missing after realization",
                binding.host_unit
            )
        })?;
        let gate = {
            let guard = host
                .lock()
                .map_err(|_| "unit registry mutex poisoned".to_string())?;
            guard.run_gate()
        };
        let gate = gate.ok_or_else(|| {
            format!(
                "DC-1 host unit '{}' has no attached RiscvSoc execution gate",
                binding.host_unit
            )
        })?;
        if built.platform.boundary(&binding.boundary_id).is_none() {
            return Err(format!(
                "DC-1 boundary '{}' was not realized",
                binding.boundary_id
            ));
        }
        built
            .platform
            .bind_domain_run_gate(binding.dpu.clone(), gate);
        info!(
            target: "platform",
            "DC-1 adapter: domain '{}' bound to boundary '{}'",
            binding.dpu.as_str(),
            binding.boundary_id
        );
    }

    Ok(built)
}
