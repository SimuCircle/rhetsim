//! Boundary side, view, window, bus and IRQ validation.

use super::super::*;
use super::check_blocks::check_boundary_blocks;

/// Validate platform-owned boundaries: two distinct side domains, local
/// view ids, memory windows and IRQ sinks.
pub(super) fn check_boundaries(
    manifest: &ExpandedManifest,
    plans: &[DomainPlan<'_>],
    report: &mut ValidationReport,
    catalog: Option<&ComponentCatalog>,
) {
    if manifest.boundaries.is_empty() {
        return;
    }

    let mut manifest_ranges: AddressRanges = HashMap::new();
    for plan in plans {
        for bus in &plan.domain.buses {
            let BusDesc::Mem {
                id,
                overlap,
                targets,
                ..
            } = bus
            else {
                continue;
            };
            if *overlap {
                continue;
            }
            for target in targets {
                let size = target.size.or_else(|| {
                    plan.domain
                        .units
                        .iter()
                        .find(|unit| unit.id == target.unit)
                        .and_then(|unit| expanded_unit_size(unit, catalog))
                });
                let Some(size) = size else {
                    continue;
                };
                let Some(end) = target.base.checked_add(size) else {
                    continue;
                };
                manifest_ranges
                    .entry((plan.path.as_str().to_string(), id.clone()))
                    .or_default()
                    .push((target.base, end, target.unit.clone()));
            }
        }
    }

    let mut seen_ids = HashSet::new();
    let mut seen_views: HashMap<String, HashSet<String>> = HashMap::new();
    let mut boundary_ranges: AddressRanges = HashMap::new();
    let mut seen_dma_ports: HashSet<String> = HashSet::new();

    for boundary in &manifest.boundaries {
        if boundary.id.is_empty() {
            report.errors.push("boundary id is empty".into());
            continue;
        }
        if !seen_ids.insert(boundary.id.clone()) {
            report.errors.push(format!(
                "boundary '{}' is declared more than once",
                boundary.id
            ));
        }
        if boundary.sync != BoundarySync::Synchronous {
            report.errors.push(format!(
                "boundary '{}' uses sync = '{}'; only synchronous boundaries are implemented in F1.5",
                boundary.id,
                boundary.sync.name()
            ));
        }
        let pcie = boundary.kind == BoundaryKind::PcieFunction;
        if boundary.declarative
            && !matches!(
                boundary.kind,
                BoundaryKind::Channel | BoundaryKind::Cxl | BoundaryKind::Chiplet
            )
        {
            report.errors.push(format!(
                "boundary '{}' uses declarative = true with kind '{}'; only channel boundaries support it",
                boundary.id,
                boundary.kind.name()
            ));
        }
        if pcie {
            if !boundary.owner.is_composite() {
                report.errors.push(format!(
                    "boundary '{}' is a pcie_function and requires owner = 'composite'",
                    boundary.id
                ));
            }
        } else if boundary.kind == BoundaryKind::ExternalDomain {
            if !boundary.owner.is_platform() {
                report.errors.push(format!(
                    "boundary '{}' is an external_domain and requires owner = 'platform'; composite-owned external domains are not supported",
                    boundary.id
                ));
            }
        } else if !boundary.owner.is_platform()
            && !(boundary.owner.is_composite() && boundary.owner_unit.is_some())
        {
            report.errors.push(format!(
                "boundary '{}' uses owner = '{}'; only platform-owned boundaries (or composite-owned boundaries with owner_unit) are implemented for kind '{}'",
                boundary.id,
                boundary.owner.name(),
                boundary.kind.name()
            ));
        }
        if boundary.sides.len() != 2 {
            report.errors.push(format!(
                "boundary '{}' must declare exactly two sides, found {}",
                boundary.id,
                boundary.sides.len()
            ));
            continue;
        }

        let mut side_domains = HashSet::new();
        for (index, side) in boundary.sides.iter().enumerate() {
            let side_name = if index == 0 { "a" } else { "b" };
            let Some(plan) = plans.iter().find(|plan| plan.domain.id == side.domain) else {
                report.errors.push(format!(
                    "boundary '{}' side {side_name}: unknown domain '{}'",
                    boundary.id, side.domain
                ));
                continue;
            };
            if !side_domains.insert(side.domain.clone())
                && boundary.kind != BoundaryKind::TranslationDomain
            {
                report.errors.push(format!(
                    "boundary '{}' sides must be in distinct domains; both use '{}'",
                    boundary.id, side.domain
                ));
            }

            if boundary.kind == BoundaryKind::ExternalDomain {
                if side.view.is_some() {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: external_domain is viewless; declare external.windows instead of side view",
                        boundary.id
                    ));
                }
                if side.window_base != 0 || side.window_size != 0 {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: external_domain sides must have window_base = 0 and window_size = 0",
                        boundary.id
                    ));
                }
                let mem_buses: Vec<&str> = plan
                    .domain
                    .buses
                    .iter()
                    .filter_map(|bus| match bus {
                        BusDesc::Mem { id, .. } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                if index == 0 {
                    if plan.execution == ExecutionBinding::Passive {
                        report.errors.push(format!(
                            "boundary '{}' side a: external_domain side a domain '{}' must not be passive",
                            boundary.id, side.domain
                        ));
                    }
                    if side.irq.is_some() || side.irq_sink.is_some() {
                        report.errors.push(format!(
                            "boundary '{}' side a: external_domain side a does not take irq/irq_sink; declare external.irqs instead",
                            boundary.id
                        ));
                    }
                    match side.bus.as_deref() {
                        Some(id) if !mem_buses.contains(&id) => report.errors.push(format!(
                            "boundary '{}' side a: bus '{}' is not a memory bus in domain '{}'",
                            boundary.id,
                            id,
                            plan.path.as_str()
                        )),
                        Some(_) => {}
                        None if mem_buses.is_empty() => report.errors.push(format!(
                            "boundary '{}' side a: domain '{}' has no memory bus for the external domain",
                            boundary.id,
                            plan.path.as_str()
                        )),
                        None if mem_buses.len() > 1 => report.errors.push(format!(
                            "boundary '{}' side a: domain '{}' has multiple memory buses; set `bus`",
                            boundary.id,
                            plan.path.as_str()
                        )),
                        None => {}
                    }
                    if let Some(external) = &boundary.external {
                        for (window_index, window) in external.windows.iter().enumerate() {
                            if window.side != BoundarySideId::A {
                                continue;
                            }
                            let view = boundary.window_view_id(window_index);
                            if plan.domain.units.iter().any(|unit| unit.id == view) {
                                report.errors.push(format!(
                                    "boundary '{}' window {}: generated view '{}' collides with a unit in domain '{}'",
                                    boundary.id,
                                    window_index,
                                    view,
                                    plan.path.as_str()
                                ));
                            }
                            if !seen_views
                                .entry(plan.path.as_str().to_string())
                                .or_default()
                                .insert(view.clone())
                            {
                                report.errors.push(format!(
                                    "boundary '{}' window {}: generated view '{}' is already used by another boundary in domain '{}'",
                                    boundary.id,
                                    window_index,
                                    view,
                                    plan.path.as_str()
                                ));
                            }
                        }
                    }
                } else {
                    if plan.execution != ExecutionBinding::Passive {
                        report.errors.push(format!(
                            "boundary '{}' side b: external_domain side b domain '{}' must be passive",
                            boundary.id, side.domain
                        ));
                    }
                    if side.bus.is_some() || side.irq.is_some() || side.irq_sink.is_some() {
                        report.errors.push(format!(
                            "boundary '{}' side b: external_domain side b must not take bus/irq/irq_sink",
                            boundary.id
                        ));
                    }
                }
                continue;
            }

            let viewless = matches!(
                boundary.kind,
                BoundaryKind::FabricPort
                    | BoundaryKind::TranslationDomain
                    | BoundaryKind::IrqDomain
                    | BoundaryKind::SecurityDomain
                    | BoundaryKind::Cxl
                    | BoundaryKind::Chiplet
            );
            if viewless {
                if side.view.is_some() {
                    report.errors.push(format!(
                        "boundary '{}' ({}) side {side_name}: viewless boundaries do not take side view '{}'",
                        boundary.id,
                        boundary.kind.name(),
                        side.view.as_deref().unwrap_or_default()
                    ));
                }
                if side.bus.is_some() || side.irq.is_some() || side.irq_sink.is_some() {
                    report.errors.push(format!(
                        "boundary '{}' ({}) sides do not take bus/irq/irq_sink",
                        boundary.id,
                        boundary.kind.name()
                    ));
                }
                continue;
            }

            if pcie {
                if index == 0 && side.domain != "root" {
                    report.errors.push(format!(
                        "boundary '{}' is a pcie_function; side a must be the root host domain",
                        boundary.id
                    ));
                }
                if index == 1 && side.domain == "root" {
                    report.errors.push(format!(
                        "boundary '{}' is a pcie_function; side b must be a child device domain",
                        boundary.id
                    ));
                }
                if side.bus.is_some() || side.irq.is_some() || side.irq_sink.is_some() {
                    report.errors.push(format!(
                        "boundary '{}' is a pcie_function; sides do not take bus/irq/irq_sink (the adapter owns the PCI data paths)",
                        boundary.id
                    ));
                }
                let view = boundary.side_view_id(side).unwrap_or_default();
                if view.is_empty() {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: view id is empty",
                        boundary.id
                    ));
                } else if !plan.domain.units.iter().any(|unit| unit.id == view) {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: view '{view}' must name a unit in domain '{}'",
                        boundary.id,
                        plan.path.as_str()
                    ));
                } else if !seen_views
                    .entry(plan.path.as_str().to_string())
                    .or_default()
                    .insert(view.clone())
                {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: view '{}' is already used by another boundary in domain '{}'",
                        boundary.id,
                        view,
                        plan.path.as_str()
                    ));
                }
                // The PCIe data paths are declarative in F1.12: no
                // window, bus or IRQ-line validation applies.
                continue;
            }
            if boundary.declarative {
                if side.view.is_some() {
                    report.errors.push(format!(
                        "boundary '{}' is declarative; sides do not take a view id",
                        boundary.id
                    ));
                }
                if side.bus.is_some() || side.irq.is_some() || side.irq_sink.is_some() {
                    report.errors.push(format!(
                        "boundary '{}' is declarative; sides do not take bus/irq/irq_sink (the adapter owns the data path)",
                        boundary.id
                    ));
                }
                // Declarative channels carry no side windows or views.
                continue;
            }

            let view = boundary.side_view_id(side).unwrap_or_default();
            if view.is_empty() {
                report.errors.push(format!(
                    "boundary '{}' side {side_name}: view id is empty",
                    boundary.id
                ));
            } else {
                if plan.domain.units.iter().any(|unit| unit.id == view) {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: view '{}' collides with a unit in domain '{}'",
                        boundary.id,
                        view,
                        plan.path.as_str()
                    ));
                }
                if !seen_views
                    .entry(plan.path.as_str().to_string())
                    .or_default()
                    .insert(view.clone())
                {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: view '{}' is already used by another boundary in domain '{}'",
                        boundary.id,
                        view,
                        plan.path.as_str()
                    ));
                }
            }

            let size = side.window_size;
            if size < MIN_BOUNDARY_WINDOW_SIZE {
                report.errors.push(format!(
                    "boundary '{}' side {side_name}: window_size 0x{size:x} is smaller than the minimum 0x{MIN_BOUNDARY_WINDOW_SIZE:x}",
                    boundary.id
                ));
            }
            if !size.is_multiple_of(4) {
                report.errors.push(format!(
                    "boundary '{}' side {side_name}: window_size 0x{size:x} must be 4-byte aligned",
                    boundary.id
                ));
            }
            if !side.window_base.is_multiple_of(4) {
                report.errors.push(format!(
                    "boundary '{}' side {side_name}: window_base 0x{:x} must be 4-byte aligned",
                    boundary.id, side.window_base
                ));
            }
            let Some(end) = side.window_base.checked_add(size) else {
                report.errors.push(format!(
                    "boundary '{}' side {side_name}: window address overflows u64",
                    boundary.id
                ));
                continue;
            };

            let mem_buses: Vec<&str> = plan
                .domain
                .buses
                .iter()
                .filter_map(|bus| match bus {
                    BusDesc::Mem { id, .. } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            let bus = match side.bus.as_deref() {
                Some(id) if mem_buses.contains(&id) => id.to_string(),
                Some(id) => {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: bus '{}' is not a memory bus in domain '{}'",
                        boundary.id,
                        id,
                        plan.path.as_str()
                    ));
                    continue;
                }
                None if mem_buses.len() == 1 => mem_buses[0].to_string(),
                None if mem_buses.is_empty() => {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: domain '{}' has no memory bus for the window",
                        boundary.id,
                        plan.path.as_str()
                    ));
                    continue;
                }
                None => {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: domain '{}' has multiple memory buses; set `bus`",
                        boundary.id,
                        plan.path.as_str()
                    ));
                    continue;
                }
            };

            let overlap = plan.domain.buses.iter().any(|candidate| {
                matches!(
                    candidate,
                    BusDesc::Mem { id, overlap, .. } if id == &bus && *overlap
                )
            });
            if !overlap {
                let key = (plan.path.as_str().to_string(), bus.clone());
                let mut conflicts: Vec<String> = Vec::new();
                if let Some(ranges) = boundary_ranges.get(&key) {
                    for (start, other_end, label) in ranges {
                        if side.window_base < *other_end && *start < end {
                            conflicts.push(label.clone());
                        }
                    }
                }
                if let Some(ranges) = manifest_ranges.get(&key) {
                    for (start, other_end, label) in ranges {
                        if side.window_base < *other_end && *start < end {
                            conflicts.push(label.clone());
                        }
                    }
                }
                for other in conflicts {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: window [0x{:x}..0x{end:x}) overlaps '{other}' in domain '{}' bus '{bus}'",
                        boundary.id,
                        side.window_base,
                        plan.path.as_str()
                    ));
                }
                boundary_ranges.entry(key).or_default().push((
                    side.window_base,
                    end,
                    format!("boundary '{}' side {side_name}", boundary.id),
                ));
            }

            match (side.irq, side.irq_sink.as_deref()) {
                (Some(_), None) => report.errors.push(format!(
                    "boundary '{}' side {side_name}: `irq` requires `irq_sink`",
                    boundary.id
                )),
                (None, Some(_)) => report.errors.push(format!(
                    "boundary '{}' side {side_name}: `irq_sink` requires `irq`",
                    boundary.id
                )),
                (Some(_), Some(sink)) if !plan.domain.units.iter().any(|unit| unit.id == sink) => {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: irq_sink '{sink}' is not a unit in domain '{}'",
                        boundary.id,
                        plan.path.as_str()
                    ));
                }
                _ => {}
            }
        }
        for port in &boundary.dma_ports {
            if !seen_dma_ports.insert(port.id.clone()) {
                report
                    .errors
                    .push(format!("DMA port '{}' is declared more than once", port.id));
            }
        }
        check_boundary_blocks(manifest, boundary, plans, catalog, report);
    }
    check_external_cross_window_aliases(manifest, plans, report);
}

fn check_external_cross_window_aliases(
    manifest: &ExpandedManifest,
    plans: &[DomainPlan<'_>],
    report: &mut ValidationReport,
) {
    struct WindowRange<'a> {
        boundary: &'a str,
        window: usize,
        domain: &'a str,
        bus: &'a str,
        start: u64,
        end: u64,
    }

    let mut side_a_windows = Vec::new();
    let mut side_b_targets = Vec::new();
    for boundary in &manifest.boundaries {
        if boundary.kind != BoundaryKind::ExternalDomain {
            continue;
        }
        let Some(external) = &boundary.external else {
            continue;
        };
        let Some(side_a) = boundary.sides.first() else {
            continue;
        };
        let Some(plan) = plans.iter().find(|plan| plan.domain.id == side_a.domain) else {
            continue;
        };
        let mem_buses: Vec<&str> = plan
            .domain
            .buses
            .iter()
            .filter_map(|bus| match bus {
                BusDesc::Mem { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let bus = match side_a.bus.as_deref() {
            Some(id) if mem_buses.contains(&id) => id,
            None if mem_buses.len() == 1 => mem_buses[0],
            _ => continue,
        };
        for (index, window) in external.windows.iter().enumerate() {
            let (start, end) = match window.side {
                BoundarySideId::A => (window.base, window.base.checked_add(window.size)),
                BoundarySideId::B => (
                    window.target_base,
                    window.target_base.checked_add(window.size),
                ),
            };
            let Some(end) = end else {
                continue;
            };
            let range = WindowRange {
                boundary: boundary.id.as_str(),
                window: index,
                domain: plan.path.as_str(),
                bus,
                start,
                end,
            };
            match window.side {
                BoundarySideId::A => side_a_windows.push(range),
                BoundarySideId::B => side_b_targets.push(range),
            }
        }
    }
    for target in &side_b_targets {
        for window in &side_a_windows {
            if target.boundary == window.boundary
                || target.domain != window.domain
                || target.bus != window.bus
            {
                continue;
            }
            if target.start < window.end && window.start < target.end {
                report.errors.push(format!(
                    "boundary '{}' side-b window {} target [0x{:x}..0x{:x}) overlaps boundary '{}' side-a window {} [0x{:x}..0x{:x}) in domain '{}' bus '{}' (cross-boundary alias)",
                    target.boundary,
                    target.window,
                    target.start,
                    target.end,
                    window.boundary,
                    window.window,
                    window.start,
                    window.end,
                    target.domain,
                    target.bus
                ));
            }
        }
    }
}
