//! Boot orchestration: configuration preflight, console, platform hooks.

use rhetsim_core::sync::MutexExt;
pub(crate) mod console;
pub(crate) mod hotplug;
pub(crate) mod plan;
pub(crate) mod platform;
pub(crate) mod power;

use rhetsim_realizer::DomainRuntime;
use std::any::Any;
use std::sync::Arc;

/// Find a shared architecture/service handle exposed by any unit in a domain.
pub(crate) fn find_shared<T: Any + Send + Sync>(domain: &DomainRuntime) -> Option<Arc<T>> {
    for id in domain.units.all_ids() {
        let Some(unit) = domain.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        let Some(handle) = guard.shared_handle() else {
            continue;
        };
        if let Ok(value) = handle.downcast::<T>() {
            return Some(value);
        }
    }
    None
}
