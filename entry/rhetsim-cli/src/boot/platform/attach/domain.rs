//! Domain, unit, console, IRQ and timer lookup helpers.

use super::super::*;
use rhetsim_core::irq::IrqProvider;
use rhetsim_core::sync::MutexExt;

pub(super) fn domain_desc<'a>(
    expanded: &'a ExpandedManifest,
    path: &DomainPath,
) -> Option<&'a rhetsim_manifest::DomainDesc> {
    if path.is_root() {
        expanded.root()
    } else {
        let leaf = path.as_str().rsplit('.').next().unwrap_or(path.as_str());
        expanded.domains.iter().find(|domain| domain.id == leaf)
    }
}

pub(super) fn cpu_unit_ids(
    expanded: &ExpandedManifest,
    path: &DomainPath,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Vec<UnitId> {
    domain_desc(expanded, path)
        .map(|domain| {
            domain
                .units
                .iter()
                .filter(|unit| {
                    rhetsim_kit::behavior::class_has_role(
                        Some(catalog),
                        &unit.kind,
                        rhetsim_kit::ComponentRole::Executable,
                    )
                })
                .map(|unit| path.qualify(&unit.id))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn declared_unit_ids(expanded: &ExpandedManifest, path: &DomainPath) -> Vec<UnitId> {
    domain_desc(expanded, path)
        .map(|domain| {
            domain
                .units
                .iter()
                .map(|unit| path.qualify(&unit.id))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn remove_unit_from_built(built: &mut BuiltPlatform, ids: &[UnitId]) {
    built
        .exec_units
        .retain(|(id, _, _)| !ids.iter().any(|unit_id| unit_id.as_str() == id));
    for scope in &mut built.scopes {
        scope.units.retain(|unit| {
            !ids.iter()
                .any(|unit_id| unit_id == unit.lock_or_recover().id())
        });
    }
}

pub(super) fn take_executable_units(
    built: &mut BuiltPlatform,
    path: &DomainPath,
    ids: &[UnitId],
) -> Result<Vec<Box<dyn Unit>>, String> {
    let domain = built
        .platform
        .domain_mut(path)
        .ok_or_else(|| format!("domain '{}' is missing after realization", path.as_str()))?;
    let mut units = Vec::with_capacity(ids.len());
    for id in ids {
        let unit = domain
            .units
            .take(id)
            .ok_or_else(|| format!("CPU unit '{}' is missing after realization", id.as_str()))?;
        units.push(unit);
    }
    Ok(units)
}

pub(super) fn console_by_id(
    domain: &rhetsim_realizer::DomainRuntime,
    id: &UnitId,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Option<Arc<dyn ConsoleIo>> {
    let unit = domain.units.get(id)?;
    let guard = unit.lock_or_recover();
    if !rhetsim_kit::behavior::class_has_role(
        Some(catalog),
        guard.kind(),
        rhetsim_kit::ComponentRole::Console,
    ) {
        return None;
    }
    guard.capability_owned::<rhetsim_kit::unit::ConsoleIoCapability>()
}

pub(super) fn primary_irq_sink(
    root: &rhetsim_realizer::DomainRuntime,
    view: &DomainView<'_>,
) -> Option<Arc<dyn rhetsim_core::irq::IrqSink>> {
    for bus in view.buses() {
        if let rhetsim_manifest::BusDesc::Irq { connections, .. } = bus {
            for connection in connections {
                let id = UnitId::new(connection.to.clone());
                if let Some(unit) = root.units.get(&id) {
                    {
                        let guard = unit.lock_or_recover();
                        if let Some(sink) =
                            guard.capability_owned::<rhetsim_kit::unit::IrqSinkCapability>()
                        {
                            return Some(sink);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(super) fn view_unit_config(view: &DomainView<'_>, id: &UnitId) -> serde_json::Value {
    view.units()
        .iter()
        .find(|unit| unit.id == id.as_str())
        .map(|unit| unit.config.clone())
        .unwrap_or(serde_json::Value::Null)
}

pub(super) fn hart_irq_providers(
    domain: &rhetsim_realizer::DomainRuntime,
) -> Vec<Arc<dyn IrqProvider>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter_map(|unit| {
            unit.lock_or_recover()
                .capability_owned::<rhetsim_kit::unit::IrqProviderCapability>()
        })
        .collect()
}

/// Collect the domain's platform timers through the foundation contract.
pub(super) fn timer_sources(domain: &rhetsim_realizer::DomainRuntime) -> Vec<Arc<dyn TimerSource>> {
    domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| domain.units.get(&id))
        .filter_map(|unit| {
            unit.lock_or_recover()
                .capability_owned::<rhetsim_kit::unit::TimerSourceCapability>()
        })
        .collect()
}
