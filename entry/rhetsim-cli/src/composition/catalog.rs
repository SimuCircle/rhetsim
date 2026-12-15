//! Component catalog composition root.

use rhetsim_manifest::ComponentRegistry;
use std::collections::BTreeSet;
use std::sync::Arc;

fn base_catalog() -> Result<rhetsim_component::ComponentCatalog, String> {
    let mut catalog = rhetsim_builtin::builtin_catalog().map_err(|error| error.to_string())?;
    // The mock CPU is a test fixture, not a production component; keep it in
    // the CLI composition for manifests/tests that reference it.
    if catalog.get("rhetsim-cpu-mock").is_none() {
        let class = rhetsim_cpu_mock::mock_cpu_class().map_err(|error| error.to_string())?;
        catalog.insert(class).map_err(|error| error.to_string())?;
    }
    crate::composition::plugins::insert_base_into(&mut catalog)?;
    Ok(catalog)
}

/// Class kinds provided by built-ins, the mock CPU and `--plugin` libraries.
/// Used as the reservation set when an IP package is loaded at runtime.
pub(crate) fn base_known_kinds() -> Result<BTreeSet<String>, String> {
    let catalog = base_catalog()?;
    Ok(catalog
        .known_kinds()
        .into_iter()
        .map(str::to_string)
        .collect())
}

pub(crate) fn catalog_and_registry(
) -> Result<(rhetsim_component::ComponentCatalog, Arc<ComponentRegistry>), String> {
    let mut catalog = base_catalog()?;
    crate::composition::plugins::insert_ip_into(&mut catalog)?;
    Ok((catalog, Arc::new(ComponentRegistry::new())))
}
