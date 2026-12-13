//! Generic manifest realization: document to runtime platform.
//!
//! The scheduler/run loop stays in the entry crate for now; this module owns
//! the realizer call, checker wiring, executable-unit scan and scope grouping.

use rhetsim_component::{Clock, ComponentCatalog, ExecutionScopeKind, ScopeId};
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{Unit, UnitCaps};
use rhetsim_manifest::{
    ComponentRegistry, FidelityRequest, ManifestDocument, Platform, Realizer,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Shared handle to a realized unit.
pub type UnitArc = Arc<Mutex<Box<dyn Unit>>>;

/// One execution scope with the units and sync buses attached to it.
pub struct BuiltScope {
    /// Scope id.
    pub id: ScopeId,
    /// Execution mode.
    pub mode: ExecutionScopeKind,
    /// Units in the scope.
    pub units: Vec<UnitArc>,
    /// Sync buses owned by the scope.
    pub sync_buses: Vec<SyncBus>,
    /// Number of executable units in the scope.
    pub exec_units: usize,
}

/// A realized platform plus the lookup/grouping data the scheduler needs.
pub struct BuiltPlatform {
    /// Realized platform graph.
    pub platform: Platform,
    /// Executable units, keyed by id and kind.
    pub exec_units: Vec<(String, String, UnitArc)>,
    /// Execution scopes in id order.
    pub scopes: Vec<BuiltScope>,
    /// Active memory checker, if any.
    pub checker: Option<Arc<MemChecker>>,
}

/// Realize a manifest document into a runtime platform.
///
/// `reserved_domains` lets the caller reserve child domains that the realizer
/// must not create itself (the DC-1 host binding uses this).
#[allow(clippy::too_many_arguments)]
pub fn build_platform(
    document: &ManifestDocument,
    manifest_dir: &Path,
    checker_mode: CheckerMode,
    timeline: Option<TimelineHandle>,
    catalog: ComponentCatalog,
    registry: Arc<ComponentRegistry>,
    reserved_domains: &[rhetsim_component::registry::DomainPath],
) -> Result<BuiltPlatform, String> {
    let mut realizer = Realizer::with_catalog_and_registry(Arc::new(catalog), registry)
        .with_clock(Clock::manual());
    if let Some(timeline) = timeline {
        realizer = realizer.with_timeline(timeline);
    }

    let mut platform = match document {
        ManifestDocument::Author(manifest) => realizer.realize_with_dir(manifest, manifest_dir),
        ManifestDocument::Expanded(expanded) => {
            if reserved_domains.is_empty() {
                realizer.realize_expanded(expanded, manifest_dir)
            } else {
                realizer.realize_expanded_reserved(expanded, manifest_dir, reserved_domains)
            }
        }
    }
    .map_err(|error| error.to_string())?;

    let checker = if checker_mode == CheckerMode::Off {
        None
    } else {
        Some(Arc::new(MemChecker::new(checker_mode)))
    };
    if let Some(checker) = &checker {
        for domain in &mut platform.domains {
            for bus in domain.buses.mem_buses.values() {
                bus.set_checker(Arc::clone(checker) as Arc<dyn Checker>);
            }
        }
    }

    for warning in &platform.warnings {
        warn!(target: "platform", "{warning}");
    }
    for (id, actual) in &platform.fidelity {
        let requested = platform
            .requested_fidelity
            .get(id)
            .and_then(|request| *request)
            .map(FidelityRequest::name)
            .unwrap_or("default");
        info!(
            target: "platform",
            "fidelity {id}: requested={requested} actual={}",
            actual.name()
        );
    }

    let mut exec_units = Vec::new();
    for unit in platform.executable_units() {
        let guard = unit
            .lock()
            .map_err(|_| "unit registry mutex poisoned".to_string())?;
        let id = guard.id().as_str().to_string();
        let kind = guard.kind().to_string();
        drop(guard);
        exec_units.push((id, kind, Arc::clone(&unit)));
    }

    let component_scopes: BTreeMap<rhetsim_core::unit::UnitId, Option<ScopeId>> = platform
        .domains
        .iter()
        .flat_map(|domain| domain.components.iter())
        .map(|component| (component.id.clone(), component.execution.scope))
        .collect();
    let mut scopes: BTreeMap<ScopeId, BuiltScope> = platform
        .scopes
        .iter()
        .map(|scope| {
            (
                scope.id(),
                BuiltScope {
                    id: scope.id(),
                    mode: scope.mode(),
                    units: Vec::new(),
                    sync_buses: Vec::new(),
                    exec_units: 0,
                },
            )
        })
        .collect();

    for domain in &mut platform.domains {
        let domain_scope = domain.execution.scope;
        let mut sync_buses: Vec<SyncBus> = std::mem::take(&mut domain.buses.sync_buses)
            .into_values()
            .collect();
        sync_buses.sort_by(|left, right| left.id.cmp(&right.id));
        if let Some(scope) = domain_scope {
            if let Some(group) = scopes.get_mut(&scope) {
                group.sync_buses.extend(sync_buses);
            }
        }
        for unit in domain.units.inner().all_units() {
            let (id, executable) = {
                let guard = unit
                    .lock()
                    .map_err(|_| "unit registry mutex poisoned".to_string())?;
                (
                    guard.id().clone(),
                    guard.caps().contains(UnitCaps::EXECUTABLE),
                )
            };
            let scope = component_scopes
                .get(&id)
                .copied()
                .flatten()
                .or(domain_scope);
            let Some(scope) = scope else {
                if executable {
                    return Err(format!("executable unit '{}' has no execution scope", id));
                }
                continue;
            };
            let group = scopes.get_mut(&scope).ok_or_else(|| {
                format!("executable unit '{}' references missing scope {scope}", id)
            })?;
            group.units.push(unit);
            if executable {
                group.exec_units += 1;
            }
        }
    }

    let scopes: Vec<BuiltScope> = scopes.into_values().collect();
    Ok(BuiltPlatform {
        platform,
        exec_units,
        scopes,
        checker,
    })
}
