//! Component catalog composition root.

use rhetsim_component::ComponentClass;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

/// Extra classes registered by embedding frontends or test harnesses.
///
/// Production CLI runs never register anything here; fixture crates use this
/// hook so they are not linked into `rhetsim-builtin`.
static EXTRA_CLASSES: OnceLock<Mutex<Vec<ComponentClass>>> = OnceLock::new();

/// Register an extra component class for this process.
pub(crate) fn register_extra_class(class: ComponentClass) -> Result<(), String> {
    let classes = EXTRA_CLASSES.get_or_init(|| Mutex::new(Vec::new()));
    let mut classes = classes
        .lock()
        .map_err(|_| "extra class registry lock poisoned".to_string())?;
    if classes.iter().any(|existing| existing.kind == class.kind) {
        return Err(format!("duplicate extra component kind '{}'", class.kind));
    }
    classes.push(class);
    Ok(())
}

fn insert_extra_into(catalog: &mut rhetsim_component::ComponentCatalog) -> Result<(), String> {
    let Some(classes) = EXTRA_CLASSES.get() else {
        return Ok(());
    };
    let classes = classes
        .lock()
        .map_err(|_| "extra class registry lock poisoned".to_string())?;
    for class in classes.iter() {
        if catalog.get(&class.kind).is_none() {
            catalog
                .insert(class.clone())
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn base_catalog() -> Result<rhetsim_component::ComponentCatalog, String> {
    let mut catalog = rhetsim_builtin::builtin_catalog().map_err(|error| error.to_string())?;
    // The mock CPU is a test fixture, not a production component; keep it in
    // the CLI composition for manifests/tests that reference it.
    if catalog.get("rhetsim-cpu-mock").is_none() {
        let class = rhetsim_cpu_mock::mock_cpu_class().map_err(|error| error.to_string())?;
        catalog.insert(class).map_err(|error| error.to_string())?;
    }
    insert_extra_into(&mut catalog)?;
    crate::composition::plugins::insert_base_into(&mut catalog)?;
    Ok(catalog)
}

/// Class kinds provided by built-ins, the mock CPU, extra registered classes
/// and `--plugin` libraries. Used as the reservation set when an IP package
/// is loaded at runtime.
pub(crate) fn base_known_kinds() -> Result<BTreeSet<String>, String> {
    let catalog = base_catalog()?;
    Ok(catalog
        .known_kinds()
        .into_iter()
        .map(str::to_string)
        .collect())
}

pub(crate) fn catalog() -> Result<rhetsim_component::ComponentCatalog, String> {
    let mut catalog = base_catalog()?;
    crate::composition::plugins::insert_ip_into(&mut catalog)?;
    Ok(catalog)
}
