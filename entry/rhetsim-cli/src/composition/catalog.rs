//! Component catalog composition root.

use rhetsim_manifest::ComponentRegistry;
use std::sync::Arc;

pub(crate) fn catalog_and_registry(
) -> Result<(rhetsim_component::ComponentCatalog, Arc<ComponentRegistry>), String> {
    let mut catalog = rhetsim_builtin::builtin_catalog().map_err(|error| error.to_string())?;
    // The mock CPU is a test fixture, not a production component; keep it in
    // the CLI composition for manifests/tests that reference it.
    if catalog.get("rhetsim-cpu-mock").is_none() {
        let class = rhetsim_cpu_mock::mock_cpu_class().map_err(|error| error.to_string())?;
        catalog.insert(class).map_err(|error| error.to_string())?;
    }
    crate::composition::plugins::insert_into(&mut catalog)?;
    Ok((catalog, Arc::new(ComponentRegistry::new())))
}
