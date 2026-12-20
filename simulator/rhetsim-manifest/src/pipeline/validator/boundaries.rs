//! Boundary, IOMMU binding and power-grant validation.

use super::*;

mod check_blocks;
mod check_kinds;
mod check_power;
mod check_references;
mod check_sides;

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
        check_sides::check_boundaries(manifest, plans, report, catalog);
    }

    pub(super) fn check_iommu_bindings(
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        check_references::check_iommu_bindings(manifest, plans, report);
    }

    /// Validate power grants: known boundary side/target, non-empty actions,
    /// capability support, always-on protection and an acyclic control graph.
    pub(super) fn check_power_grants(
        &self,
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        check_power::check_power_grants(manifest, plans, report);
    }
}
