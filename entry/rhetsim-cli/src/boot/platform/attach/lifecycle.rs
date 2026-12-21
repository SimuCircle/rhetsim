//! Domain lifecycle reset sets, boot-context reload and scope tuning.

use super::super::*;
use rhetsim_control::default_free_running_tuning;
use rhetsim_core::boot::BootContext;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::UnitCaps;

/// Collect the non-executable units of a domain as its power-lifecycle reset
/// set (units that opt out via `Unit::reset_on_domain_lifecycle` are skipped
/// by the shared lifecycle itself).
pub(super) fn reset_units_of(
    domain: &rhetsim_realizer::DomainRuntime,
) -> Vec<Arc<Mutex<Box<dyn Unit>>>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter(|unit| {
            let guard = unit.lock_or_recover();
            !UnitCaps::of(&**guard).contains(UnitCaps::EXECUTABLE)
        })
        .collect()
}

/// Boot-context provider for a child scope lifecycle: cold boots re-prepare
/// the context from disk so reboot paths reload manifest assets.
pub(super) fn child_boot_provider(
    prep: &Arc<PreparedBoot>,
    path: &DomainPath,
) -> impl Fn() -> Result<Option<BootContext>, String> + Send + Sync + 'static {
    let expanded = Arc::clone(&prep.expanded);
    let manifest_dir = prep.manifest_dir.clone();
    let catalog = Arc::clone(&prep.catalog);
    let path = path.clone();
    move || {
        let view = DomainView::at(&expanded, &path).map_err(|error| error.to_string())?;
        let Some(boot) = view.boot().cloned() else {
            return Ok(None);
        };
        let (dram_base, _) = rhetsim_manifest::boot_plan::domain_dram(&view, &catalog);
        let context =
            rhetsim_realizer::prepare_boot_context(rhetsim_realizer::BootContextRequest {
                expanded: &expanded,
                path: &path,
                boot: &boot,
                manifest_dir: &manifest_dir,
                dram_base,
                boundary_nodes: &[],
                catalog: &catalog,
                memory_override: None,
            })
            .map_err(|error| error.to_string())?;
        info!(
            target: "boot",
            "active child '{}' boot context reloaded ({}, dtb={})",
            path.as_str(),
            if boot.kernel.is_some() { "linux" } else { "bare-metal" },
            if boot.kernel.is_none() {
                "none"
            } else if boot.dtb.is_some() {
                "manifest"
            } else {
                "generated"
            }
        );
        Ok(Some(context))
    }
}

/// Assemble the per-scope tuning: shared control defaults plus the boot
/// contract marker/early-stop behavior.
pub(super) fn boot_tuning(init_marker: bool, early_stop: bool) -> MttcgTuning {
    let mut tuning = default_free_running_tuning();
    if init_marker {
        tuning.init_marker = INIT_OK_MARKER.to_vec();
    }
    tuning.early_stop_on_init = early_stop;
    tuning
}
