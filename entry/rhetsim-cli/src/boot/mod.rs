//! Boot orchestration: configuration preflight, console, platform hooks.

pub(crate) mod console;
pub(crate) mod hotplug;
pub(crate) mod plan;
pub(crate) mod platform;
pub(crate) mod power;

use rhetsim_core::host::ConsoleIo;
use rhetsim_core::unit::UnitId;
use rhetsim_realizer::DomainRuntime;
use std::any::Any;
use std::sync::Arc;

/// Find a shared architecture/service handle exposed by any unit in a domain.
pub(crate) fn find_shared<T: Any + Send + Sync>(domain: &DomainRuntime) -> Option<Arc<T>> {
    for id in domain.units.all_ids() {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let Ok(guard) = unit.lock() else {
            continue;
        };
        let Some(handle) = guard.shared_handle() else {
            continue;
        };
        if let Ok(value) = handle.downcast::<T>() {
            return Some(value);
        }
    }
    None
}

/// Find a console-capable unit, optionally constrained to a qualified id.
pub(crate) fn find_console(
    domain: &DomainRuntime,
    id: Option<&UnitId>,
) -> Option<Arc<dyn ConsoleIo>> {
    let ids: Vec<UnitId> = match id {
        Some(id) => vec![id.clone()],
        None => domain
            .units
            .all_ids()
            .into_iter()
            .filter(|id| {
                domain
                    .units
                    .get(id)
                    .and_then(|unit| unit.lock().ok().map(|guard| guard.console_io().is_some()))
                    .unwrap_or(false)
            })
            .collect(),
    };
    for id in ids {
        let unit = domain.units.get(&id)?;
        let guard = unit.lock().ok()?;
        if let Some(console) = guard.console_io() {
            return Some(console);
        }
    }
    None
}
