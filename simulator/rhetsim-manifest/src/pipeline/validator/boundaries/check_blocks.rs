//! Boundary block dispatch, owner-unit, PCIe reference and DMA port validation.

use super::super::*;
use super::check_kinds::{
    check_chiplet_block, check_cxl_block, check_external_block, check_fabric_block,
    check_irq_domain_block, check_security_block, check_translation_block,
};
use super::check_references::check_boundary_reference;

pub(super) fn check_boundary_blocks(
    manifest: &ExpandedManifest,
    boundary: &BoundaryDesc,
    plans: &[DomainPlan<'_>],
    catalog: Option<&ComponentCatalog>,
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
            if !check_fabric_block(boundary, report) {
                return;
            }
        }
        BoundaryKind::TranslationDomain => {
            if !check_translation_block(boundary, report) {
                return;
            }
        }
        BoundaryKind::IrqDomain => {
            if !check_irq_domain_block(boundary, plans, catalog, report) {
                return;
            }
        }
        BoundaryKind::SecurityDomain => check_security_block(boundary, report),
        BoundaryKind::ExternalDomain => {
            if !check_external_block(boundary, plans, catalog, report) {
                return;
            }
        }
        BoundaryKind::Cxl => {
            if !check_cxl_block(boundary, report) {
                return;
            }
        }
        BoundaryKind::Chiplet => {
            if !check_chiplet_block(boundary, report) {
                return;
            }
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
                plan.domain.id == domain && plan.domain.units.iter().any(|unit| unit.id == *owner)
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
        check_boundary_reference(
            manifest,
            boundary,
            pcie.translation.as_deref(),
            BoundaryKind::TranslationDomain,
            "translation",
            report,
        );
        check_boundary_reference(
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
            check_boundary_reference(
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
