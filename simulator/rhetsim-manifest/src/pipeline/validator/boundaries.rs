//! Boundary, power-grant, clock and shared-device validation.

use super::*;

impl Validator {
    /// Validate platform-owned boundaries: two distinct side domains, local
    /// view ids, memory windows and IRQ sinks.
    pub(super) fn check_boundaries(
        &self,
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
                    BoundaryKind::Channel
                        | BoundaryKind::ExternalDomain
                        | BoundaryKind::Cxl
                        | BoundaryKind::Chiplet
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

                let viewless = matches!(
                    boundary.kind,
                    BoundaryKind::FabricPort
                        | BoundaryKind::TranslationDomain
                        | BoundaryKind::IrqDomain
                        | BoundaryKind::SecurityDomain
                        | BoundaryKind::ExternalDomain
                        | BoundaryKind::Cxl
                        | BoundaryKind::Chiplet
                );
                if viewless {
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
                    let view = boundary.view_id(side);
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
                    }
                    // The PCIe data paths are declarative in F1.12: no
                    // window, bus or IRQ-line validation applies.
                    continue;
                }
                if boundary.declarative {
                    if side.bus.is_some() || side.irq.is_some() || side.irq_sink.is_some() {
                        report.errors.push(format!(
                            "boundary '{}' is declarative; sides do not take bus/irq/irq_sink (the adapter owns the data path)",
                            boundary.id
                        ));
                    }
                    // Declarative channels carry no side windows or views.
                    continue;
                }

                let view = boundary.view_id(side);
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
                    (Some(_), Some(sink))
                        if !plan.domain.units.iter().any(|unit| unit.id == sink) =>
                    {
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
            Self::check_boundary_blocks(manifest, boundary, plans, report);
        }
    }

    pub(super) fn check_iommu_bindings(
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        let translation_by_id: HashMap<&str, &BoundaryDesc> = manifest
            .boundaries
            .iter()
            .filter(|boundary| boundary.kind == BoundaryKind::TranslationDomain)
            .map(|boundary| (boundary.id.as_str(), boundary))
            .collect();
        let iommu_overrides: HashMap<&str, &str> = plans
            .iter()
            .flat_map(|plan| plan.domain.units.iter())
            .filter_map(|unit| {
                unit.config
                    .get("translation_domain")
                    .and_then(|value| value.as_str())
                    .map(|boundary| (unit.id.as_str(), boundary))
            })
            .collect();
        for plan in plans {
            for unit in &plan.domain.units {
                let Some(iommu) = unit.config.get("iommu").and_then(|value| value.as_str()) else {
                    continue;
                };
                if iommu.is_empty() {
                    continue;
                }
                let boundary_id = iommu_overrides.get(iommu).copied().unwrap_or(iommu);
                let unit_boundary = iommu_overrides.get(unit.id.as_str()).copied();
                let boundary = translation_by_id
                    .get(boundary_id)
                    .or_else(|| unit_boundary.and_then(|id| translation_by_id.get(id)))
                    .copied();
                match boundary {
                    None => report.errors.push(format!(
                        "unit '{}' (domain '{}'): iommu '{iommu}' requires an explicit TranslationDomain boundary '{boundary_id}'",
                        unit.id,
                        plan.path.as_str()
                    )),
                    Some(boundary) if boundary.dma_ports.is_empty() => report.errors.push(format!(
                        "unit '{}' (domain '{}'): iommu '{iommu}' requires an explicit DmaPort on boundary '{}'",
                        unit.id,
                        plan.path.as_str(),
                        boundary.id
                    )),
                    Some(_) => {}
                }
            }
        }
    }

    pub(super) fn check_boundary_blocks(
        manifest: &ExpandedManifest,
        boundary: &BoundaryDesc,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        let kind = boundary.kind;
        for (present, allowed, block) in [
            (
                boundary.fabric.is_some(),
                kind == BoundaryKind::FabricPort,
                "fabric",
            ),
            (
                boundary.translation.is_some(),
                kind == BoundaryKind::TranslationDomain,
                "translation",
            ),
            (
                boundary.irq_domain.is_some(),
                kind == BoundaryKind::IrqDomain,
                "irq_domain",
            ),
            (
                boundary.security.is_some(),
                kind == BoundaryKind::SecurityDomain,
                "security",
            ),
            (
                boundary.pcie.is_some(),
                kind == BoundaryKind::PcieFunction,
                "pcie",
            ),
            (
                boundary.external.is_some(),
                kind == BoundaryKind::ExternalDomain,
                "external",
            ),
            (boundary.cxl.is_some(), kind == BoundaryKind::Cxl, "cxl"),
            (
                boundary.chiplet.is_some(),
                kind == BoundaryKind::Chiplet,
                "chiplet",
            ),
        ] {
            if present && !allowed {
                report.errors.push(format!(
                    "boundary '{}': '{}' block is not valid for kind '{}'",
                    boundary.id,
                    block,
                    kind.name()
                ));
            }
        }
        if !boundary.dma_ports.is_empty()
            && !matches!(
                kind,
                BoundaryKind::Channel
                    | BoundaryKind::PcieFunction
                    | BoundaryKind::FabricPort
                    | BoundaryKind::TranslationDomain
                    | BoundaryKind::ExternalDomain
                    | BoundaryKind::Cxl
                    | BoundaryKind::Chiplet
            )
        {
            report.errors.push(format!(
                "boundary '{}': dma_ports are not valid for kind '{}'",
                boundary.id,
                kind.name()
            ));
        }

        match kind {
            BoundaryKind::FabricPort => {
                let Some(fabric) = &boundary.fabric else {
                    report.errors.push(format!(
                        "boundary '{}': fabric_port requires a fabric block",
                        boundary.id
                    ));
                    return;
                };
                if fabric.routes.is_empty() {
                    report.errors.push(format!(
                        "boundary '{}': fabric_port requires at least one route",
                        boundary.id
                    ));
                }
                for route in &fabric.routes {
                    if route.size == 0 {
                        report.errors.push(format!(
                            "boundary '{}': fabric route has zero size",
                            boundary.id
                        ));
                    }
                    if route.base.checked_add(route.size).is_none() {
                        report.errors.push(format!(
                            "boundary '{}': fabric route overflows u64",
                            boundary.id
                        ));
                    }
                }
                if let Some(qos) = &fabric.qos {
                    if qos.bandwidth_gbps == Some(0) {
                        report.errors.push(format!(
                            "boundary '{}': fabric QoS bandwidth_gbps must be non-zero",
                            boundary.id
                        ));
                    }
                    if qos.queue_depth == Some(0) {
                        report.errors.push(format!(
                            "boundary '{}': fabric QoS queue_depth must be non-zero",
                            boundary.id
                        ));
                    }
                    if qos
                        .class
                        .as_deref()
                        .is_some_and(|class| class.trim().is_empty())
                    {
                        report.errors.push(format!(
                            "boundary '{}': fabric QoS class must not be empty",
                            boundary.id
                        ));
                    }
                }
            }
            BoundaryKind::TranslationDomain => {
                let Some(translation) = &boundary.translation else {
                    report.errors.push(format!(
                        "boundary '{}': translation_domain requires a translation block",
                        boundary.id
                    ));
                    return;
                };
                let mut streams = HashSet::new();
                for stream in &translation.streams {
                    if !streams.insert(stream.id) {
                        report.errors.push(format!(
                            "boundary '{}': stream {:#x} is declared more than once",
                            boundary.id, stream.id
                        ));
                    }
                }
                for mapping in &translation.mappings {
                    if !streams.contains(&mapping.stream) {
                        report.errors.push(format!(
                            "boundary '{}': mapping stream {:#x} is not declared",
                            boundary.id, mapping.stream
                        ));
                    }
                    if mapping.iova_end <= mapping.iova_start {
                        report.errors.push(format!(
                            "boundary '{}': mapping range {:#x}..{:#x} is empty",
                            boundary.id, mapping.iova_start, mapping.iova_end
                        ));
                    } else if mapping
                        .pa_start
                        .checked_add(mapping.iova_end - mapping.iova_start)
                        .is_none()
                    {
                        report.errors.push(format!(
                            "boundary '{}': mapping PA {:#x} overflows u64",
                            boundary.id, mapping.pa_start
                        ));
                    }
                }
                if translation.ats || translation.pri {
                    report.warnings.push(format!(
                        "boundary '{}': ATS/PRI are declarations only in A5",
                        boundary.id
                    ));
                }
            }
            BoundaryKind::IrqDomain => {
                let Some(irq) = &boundary.irq_domain else {
                    report.errors.push(format!(
                        "boundary '{}': irq_domain requires an irq_domain block",
                        boundary.id
                    ));
                    return;
                };
                if irq.vectors == 0 {
                    report.errors.push(format!(
                        "boundary '{}': irq_domain vectors must be non-zero",
                        boundary.id
                    ));
                }
                let end = irq.intid_base.checked_add(irq.vectors);
                if end.is_none() {
                    report.errors.push(format!(
                        "boundary '{}': INTID range overflows u32",
                        boundary.id
                    ));
                }
                let mut routes = HashSet::new();
                for route in &irq.routes {
                    if !routes.insert((route.stream, route.vector)) {
                        report.errors.push(format!(
                            "boundary '{}': stream {:#x} vector {} is routed twice",
                            boundary.id, route.stream, route.vector
                        ));
                    }
                    if route.vector >= irq.vectors {
                        report.errors.push(format!(
                            "boundary '{}': vector {} is outside the declared range",
                            boundary.id, route.vector
                        ));
                    }
                    if let Some(end) = end {
                        if route.intid < irq.intid_base || route.intid >= end {
                            report.errors.push(format!(
                                "boundary '{}': INTID {} is outside {:#x}..{end:#x}",
                                boundary.id, route.intid, irq.intid_base
                            ));
                        }
                    }
                }
                if irq.its || irq.vgic {
                    report.warnings.push(format!(
                        "boundary '{}': ITS/vGIC are declarations only in A5",
                        boundary.id
                    ));
                }
            }
            BoundaryKind::SecurityDomain => {
                if boundary.security.is_none() {
                    report.errors.push(format!(
                        "boundary '{}': security_domain requires a security block",
                        boundary.id
                    ));
                }
            }
            BoundaryKind::ExternalDomain => {
                let Some(external) = &boundary.external else {
                    report.errors.push(format!(
                        "boundary '{}': external_domain requires an external block",
                        boundary.id
                    ));
                    return;
                };
                let adapter = external.adapter.trim();
                if !matches!(adapter, "qemu" | "systemc" | "rtl" | "test_double") {
                    report.errors.push(format!(
                        "boundary '{}': unknown external adapter '{}' (expected qemu, systemc, rtl or test_double)",
                        boundary.id, external.adapter
                    ));
                }
                if adapter != "test_double"
                    && external
                        .endpoint
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                {
                    report.errors.push(format!(
                        "boundary '{}': external adapter '{}' requires an endpoint",
                        boundary.id, adapter
                    ));
                }
                if external.protocol_version == 0 {
                    report.errors.push(format!(
                        "boundary '{}': external protocol_version must be non-zero",
                        boundary.id
                    ));
                }
                let windows: Vec<_> = external
                    .windows
                    .iter()
                    .map(|window| (window.side, window.base, window.size, window.target_base))
                    .collect();
                check_declared_windows(&boundary.id, "external window", &windows, report);
                report.warnings.push(format!(
                    "boundary '{}': external adapter '{}' is a declaration only in A7.3b; deterministic loopback test double runtime is used",
                    boundary.id, external.adapter
                ));
            }
            BoundaryKind::Cxl => {
                let Some(cxl) = &boundary.cxl else {
                    report.errors.push(format!(
                        "boundary '{}': cxl requires a cxl block",
                        boundary.id
                    ));
                    return;
                };
                if !cxl.io && !cxl.mem && !cxl.cache {
                    report.errors.push(format!(
                        "boundary '{}': cxl must declare at least one of io, mem or cache",
                        boundary.id
                    ));
                }
                if cxl.mem && cxl.hdm.is_empty() {
                    report.errors.push(format!(
                        "boundary '{}': cxl mem requires at least one hdm decoder",
                        boundary.id
                    ));
                }
                let windows: Vec<_> = cxl
                    .hdm
                    .iter()
                    .map(|window| (window.side, window.base, window.size, window.target_base))
                    .collect();
                check_declared_windows(&boundary.id, "cxl hdm window", &windows, report);
                if cxl.ide || cxl.tsp {
                    report.warnings.push(format!(
                        "boundary '{}': CXL IDE/TSP are declarations only in A7.3b",
                        boundary.id
                    ));
                }
                if cxl.cache {
                    report.warnings.push(format!(
                        "boundary '{}': CXL.cache coherency is a declaration only in A7.3b",
                        boundary.id
                    ));
                }
                report.warnings.push(format!(
                    "boundary '{}': CXL.io/mem/cache data paths are declarations only in A7.3b",
                    boundary.id
                ));
            }
            BoundaryKind::Chiplet => {
                let Some(chiplet) = &boundary.chiplet else {
                    report.errors.push(format!(
                        "boundary '{}': chiplet requires a chiplet block",
                        boundary.id
                    ));
                    return;
                };
                if chiplet.protocol.trim().is_empty() {
                    report.errors.push(format!(
                        "boundary '{}': chiplet protocol must not be empty",
                        boundary.id
                    ));
                }
                if chiplet.links.is_empty() {
                    report.errors.push(format!(
                        "boundary '{}': chiplet requires at least one link",
                        boundary.id
                    ));
                }
                let windows: Vec<_> = chiplet
                    .links
                    .iter()
                    .map(|window| (window.side, window.base, window.size, window.target_base))
                    .collect();
                check_declared_windows(&boundary.id, "chiplet link", &windows, report);
                if chiplet.coherency {
                    report.warnings.push(format!(
                        "boundary '{}': chiplet coherency is a declaration only in A7.3b",
                        boundary.id
                    ));
                }
                if chiplet.qos.is_some() {
                    report.warnings.push(format!(
                        "boundary '{}': chiplet QoS is a declaration only in A7.3b",
                        boundary.id
                    ));
                }
                report.warnings.push(format!(
                    "boundary '{}': chiplet die-to-die link is a declaration only in A7.3b",
                    boundary.id
                ));
            }
            BoundaryKind::Channel | BoundaryKind::PcieFunction => {}
        }

        if let Some(owner) = &boundary.owner_unit {
            if !boundary.owner.is_composite() {
                report.errors.push(format!(
                    "boundary '{}': owner_unit requires owner = 'composite'",
                    boundary.id
                ));
            }
            let owner_in = |domain: &str| {
                plans.iter().any(|plan| {
                    plan.domain.id == domain
                        && plan.domain.units.iter().any(|unit| unit.id == *owner)
                })
            };
            let owner_side = boundary.sides.iter().find(|side| owner_in(&side.domain));
            match owner_side {
                None => report.errors.push(format!(
                    "boundary '{}': owner_unit '{}' is not a unit in either side domain",
                    boundary.id, owner
                )),
                Some(owner_side) => {
                    for side in &boundary.sides {
                        if side.domain == owner_side.domain {
                            continue;
                        }
                        let parent = plans
                            .iter()
                            .find(|plan| plan.domain.id == side.domain)
                            .and_then(|plan| plan.domain.parent.as_deref());
                        if parent != Some(owner_side.domain.as_str()) {
                            report.errors.push(format!(
                                "boundary '{}': domain '{}' must be a direct child of the owner unit's domain '{}'",
                                boundary.id, side.domain, owner_side.domain
                            ));
                        }
                    }
                }
            }
        }

        if let Some(pcie) = &boundary.pcie {
            Self::check_boundary_reference(
                manifest,
                boundary,
                pcie.translation.as_deref(),
                BoundaryKind::TranslationDomain,
                "translation",
                report,
            );
            Self::check_boundary_reference(
                manifest,
                boundary,
                pcie.irq_domain.as_deref(),
                BoundaryKind::IrqDomain,
                "irq_domain",
                report,
            );
        }

        for port in &boundary.dma_ports {
            let has_translation = port.translation.is_some();
            if port.identity == has_translation {
                report.errors.push(format!(
                    "boundary '{}' DMA port '{}': set exactly one of identity or translation",
                    boundary.id, port.id
                ));
            }
            if let Some(translation) = &port.translation {
                Self::check_boundary_reference(
                    manifest,
                    boundary,
                    Some(translation),
                    BoundaryKind::TranslationDomain,
                    "translation",
                    report,
                );
            }
            let target_domain = &boundary.sides[port.target_side.index()].domain;
            if let Some(plan) = plans.iter().find(|plan| plan.domain.id == *target_domain) {
                let mem_buses: Vec<&str> = plan
                    .domain
                    .buses
                    .iter()
                    .filter_map(|bus| match bus {
                        BusDesc::Mem { id, .. } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                match port.target_bus.as_deref() {
                    Some(bus) if !mem_buses.contains(&bus) => report.errors.push(format!(
                        "boundary '{}' DMA port '{}': target_bus '{}' is not a memory bus in '{}'",
                        boundary.id, port.id, bus, target_domain
                    )),
                    None if mem_buses.len() > 1 => report.errors.push(format!(
                        "boundary '{}' DMA port '{}': domain '{}' has multiple memory buses; set target_bus",
                        boundary.id, port.id, target_domain
                    )),
                    _ => {}
                }
            }
        }
    }

    pub(super) fn check_boundary_reference(
        manifest: &ExpandedManifest,
        boundary: &BoundaryDesc,
        reference: Option<&str>,
        expected_kind: BoundaryKind,
        label: &str,
        report: &mut ValidationReport,
    ) {
        let Some(reference) = reference else {
            return;
        };
        let Some(target) = manifest
            .boundaries
            .iter()
            .find(|candidate| candidate.id == reference)
        else {
            report.errors.push(format!(
                "boundary '{}': {} reference '{}' does not exist",
                boundary.id, label, reference
            ));
            return;
        };
        if target.kind != expected_kind {
            report.errors.push(format!(
                "boundary '{}': {} reference '{}' is not a {} boundary",
                boundary.id,
                label,
                reference,
                expected_kind.name()
            ));
        }
        let domains = |value: &BoundaryDesc| -> BTreeSet<String> {
            value.sides.iter().map(|side| side.domain.clone()).collect()
        };
        if domains(boundary) != domains(target) {
            report.errors.push(format!(
                "boundary '{}': {} reference '{}' must connect the same two domains",
                boundary.id, label, reference
            ));
        }
    }

    /// Validate power grants: known boundary side/target, non-empty actions,
    /// capability support, always-on protection and an acyclic control graph.
    pub(super) fn check_power_grants(
        &self,
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        if manifest.power_grants.is_empty() {
            return;
        }
        let domains: HashMap<&str, &DomainPlan<'_>> = plans
            .iter()
            .map(|plan| (plan.domain.id.as_str(), plan))
            .collect();
        let boundaries: HashMap<&str, &crate::expanded::BoundaryDesc> = manifest
            .boundaries
            .iter()
            .map(|boundary| (boundary.id.as_str(), boundary))
            .collect();
        let mut edges: HashMap<String, Vec<String>> = HashMap::new();

        for grant in &manifest.power_grants {
            let Some(boundary) = boundaries.get(grant.boundary.as_str()) else {
                report.errors.push(format!(
                    "power grant references unknown boundary '{}'",
                    grant.boundary
                ));
                continue;
            };
            let Some(plan) = domains.get(grant.target.as_str()) else {
                report.errors.push(format!(
                    "power grant for boundary '{}' references unknown target domain '{}'",
                    grant.boundary, grant.target
                ));
                continue;
            };
            let Some(side) = boundary.sides.get(grant.side.index()) else {
                report.errors.push(format!(
                    "power grant for boundary '{}' references side {} but the boundary declares {} sides",
                    grant.boundary,
                    grant.side.name(),
                    boundary.sides.len()
                ));
                continue;
            };
            let Some(requester_plan) = domains.get(side.domain.as_str()) else {
                report.errors.push(format!(
                    "power grant for boundary '{}' side {}: unknown requester domain '{}'",
                    grant.boundary,
                    grant.side.name(),
                    side.domain
                ));
                continue;
            };
            if grant.actions.is_empty() {
                report.errors.push(format!(
                    "power grant for boundary '{}' side {} -> '{}' has no actions",
                    grant.boundary,
                    grant.side.name(),
                    grant.target
                ));
            }
            let mut actions = HashSet::new();
            for action in &grant.actions {
                if !actions.insert(*action) {
                    report.errors.push(format!(
                        "power grant for boundary '{}' side {} -> '{}' lists action '{}' more than once",
                        grant.boundary,
                        grant.side.name(),
                        grant.target,
                        action.name()
                    ));
                }
            }
            if !boundary
                .kind
                .capabilities()
                .contains(BoundaryCapabilities::POWER_CONTROL)
            {
                report.errors.push(format!(
                    "power grant for boundary '{}': boundary kind '{}' does not support power control",
                    grant.boundary,
                    boundary.kind.name()
                ));
            }
            if plan.domain.always_on && actions.contains(&PowerAction::Off) {
                report.errors.push(format!(
                    "power grant for boundary '{}' side {} -> '{}': target domain is always_on and cannot be granted 'off'",
                    grant.boundary,
                    grant.side.name(),
                    grant.target
                ));
            }
            edges
                .entry(requester_plan.domain.id.clone())
                .or_default()
                .push(plan.domain.id.clone());
        }

        fn visit(
            node: &str,
            edges: &HashMap<String, Vec<String>>,
            colors: &mut HashMap<String, u8>,
        ) -> Option<String> {
            match colors.get(node).copied().unwrap_or(0) {
                1 => return Some(node.to_string()),
                2 => return None,
                _ => {}
            }
            colors.insert(node.to_string(), 1);
            if let Some(neighbors) = edges.get(node) {
                for neighbor in neighbors {
                    if let Some(cycle) = visit(neighbor, edges, colors) {
                        return Some(cycle);
                    }
                }
            }
            colors.insert(node.to_string(), 2);
            None
        }

        let mut colors: HashMap<String, u8> = HashMap::new();
        let nodes: Vec<String> = edges.keys().cloned().collect();
        for node in nodes {
            if let Some(cycle) = visit(&node, &edges, &mut colors) {
                report.errors.push(format!(
                    "power grant control graph contains a cycle involving domain '{cycle}'"
                ));
                break;
            }
        }
    }

    pub(super) fn check_domain_clock(&self, plan: &DomainPlan<'_>, report: &mut ValidationReport) {
        let Some(clock) = &plan.domain.clock else {
            return;
        };
        if plan.execution == ExecutionBinding::Passive {
            report.errors.push(format!(
                "domain '{}' is Passive and cannot declare a clock",
                plan.path.as_str()
            ));
        }
        if clock.ratio_num == 0 || clock.ratio_den == 0 {
            report.errors.push(format!(
                "domain '{}': clock ratio {} / {} must be non-zero",
                plan.path.as_str(),
                clock.ratio_num,
                clock.ratio_den
            ));
        }
        if clock.frequency_hz == Some(0) {
            report.errors.push(format!(
                "domain '{}': clock frequency_hz must be non-zero",
                plan.path.as_str()
            ));
        }
    }

    pub(super) fn check_shared_devices(
        plan: &DomainPlan<'_>,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        let Some(shared) = &plan.domain.shared_devices else {
            return;
        };
        let label = plan.path.as_str();
        if plan.path.is_root() {
            report.errors.push(format!(
                "root domain '{label}' cannot declare shared_devices"
            ));
            return;
        }
        if shared.domain.is_empty() {
            report
                .errors
                .push(format!("domain '{label}': shared_devices.domain is empty"));
            return;
        }
        if plan.execution == ExecutionBinding::Passive {
            report.errors.push(format!(
                "domain '{label}' is Passive and cannot share devices"
            ));
        } else if !matches!(plan.execution, ExecutionBinding::Local(_)) {
            report.errors.push(format!(
                "shared-device domain '{label}' requires execution = {{ local = \"...\" }}"
            ));
        }
        let Some(provider_path) = resolve_shared_provider_path(plan, plans, &shared.domain) else {
            report.errors.push(format!(
                "domain '{label}': shared_devices domain '{}' must be an ancestor domain",
                shared.domain
            ));
            return;
        };
        let Some(provider) = plans
            .iter()
            .find(|candidate| candidate.path == provider_path)
        else {
            return;
        };
        if provider.execution == ExecutionBinding::Passive {
            report.errors.push(format!(
                "domain '{label}': shared-device provider '{}' must not be Passive",
                provider_path.as_str()
            ));
        }
        let mem_buses = provider
            .domain
            .buses
            .iter()
            .filter(|bus| matches!(bus, BusDesc::Mem { .. }))
            .count();
        if mem_buses == 0 {
            report.errors.push(format!(
                "domain '{label}': shared-device provider '{}' must declare at least one memory bus",
                provider_path.as_str()
            ));
        }
    }
}
