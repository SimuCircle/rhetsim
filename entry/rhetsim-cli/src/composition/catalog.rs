//! Component catalog composition root.

use rhetsim_core::sync::MutexExt;
use rhetsim_kit::ComponentClass;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// Extra classes registered by embedding frontends or test harnesses.
///
/// Production CLI runs never register anything here; fixture crates use this
/// hook so they are not linked into `rhetsim-builtin`. The set is clearable
/// through [`super::reset_process_state`] for repeated in-process runs.
static EXTRA_CLASSES: Mutex<Vec<ComponentClass>> = Mutex::new(Vec::new());

/// Register an extra component class for this process.
pub(crate) fn register_extra_class(class: ComponentClass) -> Result<(), String> {
    let mut classes = EXTRA_CLASSES.lock_or_recover();
    if classes.iter().any(|existing| existing.kind == class.kind) {
        return Err(format!("duplicate extra component kind '{}'", class.kind));
    }
    classes.push(class);
    Ok(())
}

fn insert_extra_into(catalog: &mut rhetsim_kit::ComponentCatalog) -> Result<(), String> {
    let classes = EXTRA_CLASSES.lock_or_recover();
    for class in classes.iter() {
        if catalog.get(&class.kind).is_none() {
            catalog
                .insert(class.clone())
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Clear extra classes registered for this process.
pub(crate) fn reset_extra_classes() {
    EXTRA_CLASSES.lock_or_recover().clear();
}

fn base_catalog() -> Result<rhetsim_kit::ComponentCatalog, String> {
    let mut catalog = rhetsim_builtin::builtin_catalog().map_err(|error| error.to_string())?;
    insert_extra_into(&mut catalog)?;
    crate::composition::plugins::insert_base_into(&mut catalog)?;
    Ok(catalog)
}

/// Class kinds provided by built-ins, extra registered classes and
/// `--plugin` libraries. Used as the reservation set when an IP package is
/// loaded at runtime.
pub(crate) fn base_known_kinds() -> Result<BTreeSet<String>, String> {
    let catalog = base_catalog()?;
    Ok(catalog
        .known_kinds()
        .into_iter()
        .map(str::to_string)
        .collect())
}

pub fn catalog() -> Result<rhetsim_kit::ComponentCatalog, String> {
    let mut catalog = base_catalog()?;
    crate::composition::plugins::insert_ip_into(&mut catalog)?;
    Ok(catalog)
}
