//! Boundary reference and IOMMU binding validation.

use super::super::*;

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
