//! Per-kind boundary block validation helpers.

use super::super::*;

pub(super) fn check_fabric_block(boundary: &BoundaryDesc, report: &mut ValidationReport) -> bool {
    let Some(fabric) = &boundary.fabric else {
        report.errors.push(format!(
            "boundary '{}': fabric_port requires a fabric block",
            boundary.id
        ));
        return false;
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
    true
}

pub(super) fn check_translation_block(
    boundary: &BoundaryDesc,
    report: &mut ValidationReport,
) -> bool {
    let Some(translation) = &boundary.translation else {
        report.errors.push(format!(
            "boundary '{}': translation_domain requires a translation block",
            boundary.id
        ));
        return false;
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
    true
}

pub(super) fn check_irq_domain_block(
    boundary: &BoundaryDesc,
    plans: &[DomainPlan<'_>],
    catalog: Option<&ComponentCatalog>,
    report: &mut ValidationReport,
) -> bool {
    let Some(irq) = &boundary.irq_domain else {
        report.errors.push(format!(
            "boundary '{}': irq_domain requires an irq_domain block",
            boundary.id
        ));
        return false;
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
    let side_a_domain = boundary.sides.first().map(|side| side.domain.as_str());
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
        if let Some(sink) = route.irq_sink.as_deref() {
            let plan =
                side_a_domain.and_then(|domain| plans.iter().find(|plan| plan.domain.id == domain));
            let Some(plan) = plan else {
                report.errors.push(format!(
                    "boundary '{}': route stream {:#x} vector {} irq_sink '{}' requires a known side A domain",
                    boundary.id, route.stream, route.vector, sink
                ));
                continue;
            };
            let Some(unit) = plan.domain.units.iter().find(|unit| unit.id == sink) else {
                report.errors.push(format!(
                    "boundary '{}': route stream {:#x} vector {} irq_sink '{}' is not a unit in side a domain '{}'",
                    boundary.id, route.stream, route.vector, sink, plan.domain.id
                ));
                continue;
            };
            if let Some(catalog) = catalog {
                match catalog.get(&unit.kind) {
                    Some(class) if class.caps.contains(UnitCaps::IRQ_SINK) => {}
                    Some(class) => report.errors.push(format!(
                        "boundary '{}': route stream {:#x} vector {} irq_sink '{}' (kind '{}') does not declare IRQ_SINK",
                        boundary.id, route.stream, route.vector, sink, class.kind
                    )),
                    None => report.errors.push(format!(
                        "boundary '{}': route stream {:#x} vector {} irq_sink '{}' has unknown kind '{}'",
                        boundary.id, route.stream, route.vector, sink, unit.kind
                    )),
                }
            }
        }
    }
    if irq.its || irq.vgic {
        report.warnings.push(format!(
            "boundary '{}': ITS/vGIC are declarations only in A5",
            boundary.id
        ));
    }
    true
}

pub(super) fn check_security_block(boundary: &BoundaryDesc, report: &mut ValidationReport) {
    if boundary.security.is_none() {
        report.errors.push(format!(
            "boundary '{}': security_domain requires a security block",
            boundary.id
        ));
    }
}

pub(super) fn check_external_block(
    boundary: &BoundaryDesc,
    plans: &[DomainPlan<'_>],
    catalog: Option<&ComponentCatalog>,
    report: &mut ValidationReport,
) -> bool {
    let Some(external) = &boundary.external else {
        report.errors.push(format!(
            "boundary '{}': external_domain requires an external block",
            boundary.id
        ));
        return false;
    };
    let adapter = external.adapter.trim();
    if adapter != external.adapter {
        report.errors.push(format!(
            "boundary '{}': external adapter must not have leading or trailing whitespace ('{}')",
            boundary.id, external.adapter
        ));
    }
    if !matches!(adapter, "qemu" | "systemc" | "rtl" | "test_double") {
        report.errors.push(format!(
            "boundary '{}': unknown external adapter '{}' (expected qemu, systemc, rtl or test_double)",
            boundary.id, external.adapter
        ));
    }
    if external.protocol_version != 1 {
        report.errors.push(format!(
            "boundary '{}': external protocol_version {} is not supported (expected 1)",
            boundary.id, external.protocol_version
        ));
    }
    const MAX_EXTERNAL_TIMEOUT_MS: u64 = 60_000;
    if let Some(timeout_ms) = external.timeout_ms {
        if timeout_ms == 0 {
            report.errors.push(format!(
                "boundary '{}': external timeout_ms must be non-zero",
                boundary.id
            ));
        } else if timeout_ms > MAX_EXTERNAL_TIMEOUT_MS {
            report.errors.push(format!(
                "boundary '{}': external timeout_ms must be <= {MAX_EXTERNAL_TIMEOUT_MS}",
                boundary.id
            ));
        }
    }
    if let Some(command) = &external.command {
        if command.is_empty() || command[0].trim().is_empty() {
            report.errors.push(format!(
                "boundary '{}': external command argv must not be empty",
                boundary.id
            ));
        }
    }
    let endpoint = external.endpoint.as_deref().map(str::trim);
    if let Some(raw) = external.endpoint.as_deref() {
        if raw != raw.trim() {
            report.errors.push(format!(
                "boundary '{}': external endpoint must not have leading or trailing whitespace ('{}')",
                boundary.id, raw
            ));
        }
    }
    if adapter == "test_double" {
        if let Some(raw) = endpoint {
            if raw != "inproc" {
                report.errors.push(format!(
                    "boundary '{}': test_double endpoint must be 'inproc' (got '{}')",
                    boundary.id, raw
                ));
            }
        }
        if external.command.is_some() {
            report.errors.push(format!(
                "boundary '{}': test_double adapter must not declare command",
                boundary.id
            ));
        }
    } else if matches!(adapter, "qemu" | "systemc" | "rtl") {
        match endpoint {
            None | Some("") => report.errors.push(format!(
                "boundary '{}': external adapter '{}' requires an endpoint",
                boundary.id, adapter
            )),
            Some("inproc") => report.errors.push(format!(
                "boundary '{}': external adapter '{}' does not support the inproc endpoint",
                boundary.id, adapter
            )),
            Some("stdio") => {
                if external.command.is_none() {
                    report.errors.push(format!(
                        "boundary '{}': external adapter '{}' with stdio endpoint requires a command",
                        boundary.id, adapter
                    ));
                }
            }
            Some(raw) => match raw.strip_prefix("unix:") {
                Some(path) if !path.trim().is_empty() => {}
                Some(_) => report.errors.push(format!(
                    "boundary '{}': external unix endpoint path must not be empty",
                    boundary.id
                )),
                None => report.errors.push(format!(
                    "boundary '{}': unsupported external endpoint '{}' (expected unix:<path> or stdio)",
                    boundary.id, raw
                )),
            },
        }
        if external.windows.is_empty() && external.irqs.is_empty() {
            report.errors.push(format!(
                "boundary '{}': external adapter '{}' requires at least one window or irq",
                boundary.id, adapter
            ));
        }
    }
    let windows: Vec<_> = external
        .windows
        .iter()
        .map(|window| (window.side, window.base, window.size, window.target_base))
        .collect();
    check_declared_windows(&boundary.id, "external window", &windows, report);
    for window in &external.windows {
        if (window.size != 0 && window.size % 4096 != 0)
            || (window.base != 0 && window.base % 4096 != 0)
            || (window.target_base != 0 && window.target_base % 4096 != 0)
        {
            report.errors.push(format!(
                "boundary '{}': external window side {} base {:#x} size {:#x} target_base {:#x} must be 4 KiB aligned",
                boundary.id,
                window.side.name(),
                window.base,
                window.size,
                window.target_base
            ));
        }
    }
    let side_a_ranges: Vec<(u64, u64)> = external
        .windows
        .iter()
        .filter(|window| window.side == BoundarySideId::A)
        .filter_map(|window| {
            window
                .base
                .checked_add(window.size)
                .map(|end| (window.base, end))
        })
        .collect();
    for window in external
        .windows
        .iter()
        .filter(|window| window.side == BoundarySideId::B)
    {
        let start = window.target_base;
        let Some(end) = start.checked_add(window.size) else {
            continue;
        };
        for (a_start, a_end) in &side_a_ranges {
            if start < *a_end && *a_start < end {
                report.errors.push(format!(
                    "boundary '{}': external windows have self-overlap: side-b window target [{start:#x}..{end:#x}) overlaps side-a window [{a_start:#x}..{a_end:#x})",
                    boundary.id
                ));
                break;
            }
        }
    }
    let mut irq_ids = HashSet::new();
    let side_a_domain = boundary.sides.first().map(|side| side.domain.as_str());
    for irq in &external.irqs {
        let id = irq.id.trim();
        if id.is_empty() {
            report.errors.push(format!(
                "boundary '{}': external irq id must not be empty",
                boundary.id
            ));
        } else if !irq_ids.insert(id.to_string()) {
            report.errors.push(format!(
                "boundary '{}': external irq id '{}' is declared more than once",
                boundary.id, id
            ));
        }
        if irq.sink.trim().is_empty() {
            report.errors.push(format!(
                "boundary '{}': external irq '{}': sink must not be empty",
                boundary.id, id
            ));
        } else if let Some(plan) =
            side_a_domain.and_then(|domain| plans.iter().find(|plan| plan.domain.id == domain))
        {
            match plan.domain.units.iter().find(|unit| unit.id == irq.sink) {
                None => report.errors.push(format!(
                    "boundary '{}': external irq '{}': sink '{}' is not a unit in side a domain '{}'",
                    boundary.id, id, irq.sink, plan.domain.id
                )),
                Some(unit) => {
                    if let Some(catalog) = catalog {
                        match catalog.get(&unit.kind) {
                            Some(class) if class.caps.contains(UnitCaps::IRQ_SINK) => {}
                            Some(class) => report.errors.push(format!(
                                "boundary '{}': external irq '{}': sink '{}' (kind '{}') does not declare IRQ_SINK",
                                boundary.id, id, irq.sink, class.kind
                            )),
                            None => report.errors.push(format!(
                                "boundary '{}': external irq '{}': sink '{}' has unknown kind '{}'",
                                boundary.id, id, irq.sink, unit.kind
                            )),
                        }
                    }
                }
            }
        }
        if !matches!(irq.kind.as_str(), "level" | "edge") {
            report.errors.push(format!(
                "boundary '{}': external irq '{}': kind '{}' must be level or edge",
                boundary.id, id, irq.kind
            ));
        }
    }
    true
}

pub(super) fn check_cxl_block(boundary: &BoundaryDesc, report: &mut ValidationReport) -> bool {
    let Some(cxl) = &boundary.cxl else {
        report.errors.push(format!(
            "boundary '{}': cxl requires a cxl block",
            boundary.id
        ));
        return false;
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
    true
}

pub(super) fn check_chiplet_block(boundary: &BoundaryDesc, report: &mut ValidationReport) -> bool {
    let Some(chiplet) = &boundary.chiplet else {
        report.errors.push(format!(
            "boundary '{}': chiplet requires a chiplet block",
            boundary.id
        ));
        return false;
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
    true
}
