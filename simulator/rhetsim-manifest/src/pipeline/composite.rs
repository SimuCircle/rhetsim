//! Composite expansion (A5).
//!
//! A component class may declare a child domain template and ports. Every
//! instance of that class stays in its parent domain as the composite owner;
//! expansion adds one child domain directly under the parent and one
//! composite-owned boundary per port.

use crate::expanded::{
    BoundaryDesc, BoundaryOwner, BoundarySideDesc, BoundarySync, DomainDesc, ExpandedManifest,
    ExpandedUnit,
};
use crate::manifest::BusDesc;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::ExecutionBinding;
use rhetsim_kit::{BoundaryKind, ComponentCatalog, CompositeExpandCtx, CompositePortDesc};
use serde::Deserialize;
use std::collections::{BTreeSet, VecDeque};

/// Domain template fields accepted from a component class (no id/parent).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DomainTemplate {
    #[serde(default)]
    execution: ExecutionBinding,
    #[serde(default)]
    always_on: bool,
    #[serde(default = "default_initial_power")]
    initial_power: rhetsim_kit::DomainPowerState,
    #[serde(default)]
    wake: Vec<crate::expanded::WakeSourceDesc>,
    #[serde(default)]
    boot: Option<crate::manifest::BootDesc>,
    #[serde(default)]
    shared_devices: Option<crate::expanded::SharedDevicesDesc>,
    #[serde(default)]
    clock: Option<crate::expanded::DomainClockDesc>,
    #[serde(default)]
    units: Vec<ExpandedUnit>,
    #[serde(default)]
    buses: Vec<BusDesc>,
}

/// Maximum nesting depth of composite expansion.
///
/// Root children have depth 1. Classes whose child templates contain the same
/// composite class again would otherwise expand forever; a bounded depth turns
/// that into an explicit configuration error.
pub const MAX_COMPOSITE_DEPTH: usize = 16;

/// Expand every composite component instance into child domains and ports.
///
/// Expansion runs as a worklist to a fixed point: a generated child domain is
/// queued and may itself contain composite units. It is idempotence-guarded:
/// an already-generated child (matching parent) is skipped, while any unrelated
/// id collision is an error rather than a silent overwrite.
pub fn expand_composites(
    expanded: &ExpandedManifest,
    catalog: &ComponentCatalog,
) -> RhetResult<ExpandedManifest> {
    let mut result = expanded.clone();
    let mut domain_ids: BTreeSet<String> = result.domains.iter().map(|d| d.id.clone()).collect();
    let mut boundary_ids: BTreeSet<String> = result
        .boundaries
        .iter()
        .map(|boundary| boundary.id.clone())
        .collect();
    let initial_domains = result.domains.clone();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    for index in 0..initial_domains.len() {
        let depth = domain_depth(&initial_domains, index)?;
        queue.push_back((index, depth));
    }

    while let Some((domain_index, depth)) = queue.pop_front() {
        let parent_id = result.domains[domain_index].id.clone();
        let units = result.domains[domain_index].units.clone();
        for unit in units {
            let Some(class) = catalog.get(&unit.kind) else {
                // Declared domains still fail early for an unknown kind (the
                // historical behavior). Generated child templates are checked
                // by the validator/realizer, which own the full catalog view.
                if domain_index < initial_domains.len() {
                    return Err(RhetError::InvalidConfig(format!(
                        "unknown unit kind '{}' for '{}'",
                        unit.kind,
                        DomainPath::new(parent_id.clone()).qualify(&unit.id)
                    )));
                }
                continue;
            };
            let Some(composite) = &class.composite else {
                continue;
            };
            let child_id = child_domain_id(&parent_id, &unit.id);
            if domain_ids.contains(&child_id) {
                // Idempotent re-expansion: an already-expanded input still
                // contains the composite unit while its child domain exists.
                // A child whose parent matches is the expansion of this very
                // unit, so skip it; anything else is a real id conflict.
                let is_own_child = result.domains.iter().any(|existing| {
                    existing.id == child_id
                        && existing.parent.as_deref() == Some(parent_id.as_str())
                });
                if is_own_child {
                    continue;
                }
                return Err(RhetError::InvalidConfig(format!(
                    "composite unit '{}' in domain '{}' would create existing domain '{}'",
                    unit.id, parent_id, child_id
                )));
            }
            if depth >= MAX_COMPOSITE_DEPTH {
                return Err(RhetError::InvalidConfig(format!(
                    "composite expansion exceeded maximum depth {MAX_COMPOSITE_DEPTH} at unit '{}' in domain '{}'",
                    unit.id, parent_id
                )));
            }
            let child_domain = match &composite.child_domain_factory {
                Some(factory) => factory
                    .child_domain(&CompositeExpandCtx {
                        parent_domain: &parent_id,
                        unit_id: &unit.id,
                        kind: &unit.kind,
                        config: &unit.config,
                    })
                    .map_err(|error| {
                        RhetError::InvalidConfig(format!(
                            "component class '{}' unit '{}': composite child domain: {error}",
                            unit.kind, unit.id
                        ))
                    })?,
                None => composite.child_domain.clone(),
            };
            let template: DomainTemplate =
                serde_json::from_value(child_domain).map_err(|error| {
                    RhetError::InvalidConfig(format!(
                        "component class '{}': invalid composite child domain: {error}",
                        unit.kind
                    ))
                })?;
            let child_units: BTreeSet<&str> =
                template.units.iter().map(|unit| unit.id.as_str()).collect();
            let mut boundaries = Vec::with_capacity(composite.ports.len());
            for port in &composite.ports {
                let boundary_id = format!("{child_id}.{}", port.suffix);
                if !boundary_ids.insert(boundary_id.clone()) {
                    return Err(RhetError::InvalidConfig(format!(
                        "composite unit '{}' would create existing boundary '{boundary_id}'",
                        unit.id
                    )));
                }
                boundaries.push(port_boundary(
                    &boundary_id,
                    &parent_id,
                    &child_id,
                    &unit.id,
                    &child_units,
                    port,
                )?);
            }
            result.domains.push(DomainDesc {
                id: child_id.clone(),
                parent: Some(parent_id.clone()),
                execution: template.execution,
                always_on: template.always_on,
                initial_power: template.initial_power,
                wake: template.wake,
                boot: template.boot,
                shared_devices: template.shared_devices,
                clock: template.clock,
                units: template.units,
                buses: template.buses,
            });
            let child_index = result.domains.len() - 1;
            domain_ids.insert(child_id);
            result.boundaries.extend(boundaries);
            queue.push_back((child_index, depth + 1));
        }
    }
    Ok(result)
}

/// Nesting depth of a declared domain (root depth 0, root children depth 1).
fn domain_depth(domains: &[DomainDesc], index: usize) -> RhetResult<usize> {
    let mut current = index;
    let mut seen = BTreeSet::new();
    let mut depth = 0usize;
    loop {
        if !seen.insert(current) {
            return Err(RhetError::InvalidConfig(format!(
                "domain '{}' has a parent cycle",
                domains[index].id
            )));
        }
        let Some(parent) = domains[current].parent.as_deref() else {
            return Ok(depth);
        };
        let parent_index = domains
            .iter()
            .position(|domain| domain.id == parent)
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "domain '{}' has unknown parent '{}'",
                    domains[current].id, parent
                ))
            })?;
        current = parent_index;
        depth += 1;
    }
}

fn default_initial_power() -> rhetsim_kit::DomainPowerState {
    rhetsim_kit::DomainPowerState::On
}

fn child_domain_id(parent: &str, unit: &str) -> String {
    if DomainPath::new(parent).is_root() {
        unit.to_string()
    } else {
        // Domain ids must be single path segments (hierarchy is carried by
        // `parent`), so flatten the parent id with a separator instead of a
        // dot. Id collisions are rejected by the caller's set check.
        format!("{parent}-{unit}")
    }
}

fn port_boundary(
    boundary_id: &str,
    parent_domain: &str,
    child_domain: &str,
    owner_unit: &str,
    child_units: &BTreeSet<&str>,
    port: &CompositePortDesc,
) -> RhetResult<BoundaryDesc> {
    let (view_a, view_b) = match (port.kind, port.declarative) {
        (BoundaryKind::PcieFunction, false) => {
            let child_view = port.child_view.as_deref().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "composite port '{boundary_id}' is a pcie_function and requires child_view"
                ))
            })?;
            if !child_units.contains(child_view) {
                return Err(RhetError::InvalidConfig(format!(
                    "composite port '{boundary_id}': child_view '{child_view}' is not a unit in domain '{child_domain}'"
                )));
            }
            (Some(owner_unit.to_string()), Some(child_view.to_string()))
        }
        (BoundaryKind::Channel, true) => (None, None),
        (kind, _) => {
            return Err(RhetError::NotSupported(if kind == BoundaryKind::Channel {
                "composite channel ports must be declarative in A5"
            } else {
                "only pcie_function and declarative channel composite ports are supported in A5"
            }));
        }
    };
    // Declarative channel ports have no side views or windows; concrete
    // ports map the port's window into both domains.
    let (window_base, window_size) = if port.declarative {
        (0, 0)
    } else {
        (port.window_base, port.window_size)
    };
    let side = |domain: &str, view: Option<String>| BoundarySideDesc {
        domain: domain.to_string(),
        view,
        bus: None,
        window_base,
        window_size,
        irq: None,
        irq_sink: None,
    };
    Ok(BoundaryDesc {
        id: boundary_id.to_string(),
        kind: port.kind,
        owner: BoundaryOwner::Composite,
        owner_unit: Some(owner_unit.to_string()),
        sync: BoundarySync::default(),
        declarative: port.declarative,
        sides: vec![side(parent_domain, view_a), side(child_domain, view_b)],
        ..BoundaryDesc::default()
    })
}
