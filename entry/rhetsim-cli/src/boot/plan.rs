//! Boot plan: resolve root/child views, assets and reserved child runtimes.

use crate::composition::catalog::catalog_and_registry;
use rhetsim_component::{Clock, ExecutionBinding};
use rhetsim_cpu_profile::CpuArch;
use rhetsim_hotplug::SlotSpec;
use rhetsim_manifest::{BootAssetPlan, DomainView, ExpandedManifest, SlotTemplateDesc};
use rhetsim_realizer::{ChildDomains, Realizer};
use std::path::Path;
use std::sync::Arc;

pub(crate) struct BootPlan<'a> {
    pub(crate) expanded: &'a ExpandedManifest,
    pub(crate) root: DomainView<'a>,
    pub(crate) arch: CpuArch,
    pub(crate) child_views: Vec<DomainView<'a>>,
    pub(crate) children: ChildDomains,
    pub(crate) boot_assets: BootAssetPlan,
    /// Predeclared hotplug slots carried into the boot path.
    pub(crate) slots: Vec<SlotSpec>,
    /// Slot templates available to the boot hotplug controller.
    pub(crate) slot_templates: Vec<SlotTemplateDesc>,
}

pub(crate) fn boot_plan<'a>(
    expanded: &'a ExpandedManifest,
    manifest_dir: &Path,
) -> Result<BootPlan<'a>, String> {
    if expanded.domains.is_empty() {
        return Err("expanded manifest has no domains".to_string());
    }

    let plans = expanded
        .domain_plan()
        .map_err(|error| format!("invalid domain tree: {error}"))?;
    let root =
        DomainView::root(expanded).map_err(|error| format!("invalid domain tree: {error}"))?;
    if !expanded.boundaries.is_empty() {
        let mem_buses = root
            .buses()
            .iter()
            .filter(|bus| matches!(bus, rhetsim_manifest::BusDesc::Mem { .. }))
            .count();
        if mem_buses != 1 {
            return Err(
                "boundaries on the boot path require exactly one root memory bus".to_string(),
            );
        }
    }

    let detected_arch = crate::boot::arch::detect_root_arch(&root)?;
    let arch = crate::boot::arch::validate_root(&root, detected_arch)?;

    let boot_assets = rhetsim_manifest::plan_boot_assets(expanded, manifest_dir)
        .map_err(|error| format!("invalid boot assets: {error}"))?;

    let child_plans: Vec<&rhetsim_manifest::DomainPlan<'_>> =
        plans.iter().filter(|plan| !plan.path.is_root()).collect();
    let mut booted = Vec::new();
    for plan in &child_plans {
        if plan.execution == ExecutionBinding::Passive {
            continue;
        }
        let child = boot_assets.domain(&plan.path).ok_or_else(|| {
            format!(
                "child domain '{}' is missing from the boot asset plan",
                plan.path.as_str()
            )
        })?;
        if !child.runnable {
            return Err(format!(
                "child domain '{}': {}",
                plan.path.as_str(),
                child.reason.as_deref().unwrap_or("not bootable")
            ));
        }
        booted.push(plan.path.clone());
    }

    let mut child_views = Vec::with_capacity(child_plans.len());
    for plan in &child_plans {
        child_views.push(
            DomainView::at(expanded, &plan.path)
                .map_err(|error| format!("invalid domain tree: {error}"))?,
        );
    }

    let mut children = if child_views.is_empty() {
        ChildDomains::default()
    } else {
        let (catalog, registry) = catalog_and_registry()?;
        let realizer = Realizer::with_catalog_and_registry(Arc::new(catalog), registry)
            .with_clock(Clock::manual());
        realizer
            .realize_child_domains_for_boot(expanded, manifest_dir, &booted)
            .map_err(|error| error.to_string())?
    };

    for path in &booted {
        let child = children
            .boot_domains
            .iter()
            .find(|child| &child.path == path)
            .ok_or_else(|| {
                format!(
                    "child domain '{}': boot runtime was not reserved",
                    path.as_str()
                )
            })?;
        let scope_id = child.execution.scope.ok_or_else(|| {
            format!(
                "active child domain '{}' must own a dedicated execution scope; \
                 use execution = {{ local = \"deterministic\" }}",
                path.as_str()
            )
        })?;
        let scope = children.scope(scope_id).ok_or_else(|| {
            format!(
                "child domain '{}': execution scope {scope_id} is missing",
                path.as_str()
            )
        })?;
        if scope.domains().len() != 1 || &scope.domains()[0] != path {
            return Err(format!(
                "active child domain '{}' must own a dedicated execution scope; \
                 use execution = {{ local = \"deterministic\" }}",
                path.as_str()
            ));
        }
    }

    children
        .warnings
        .extend(boot_assets.warnings.iter().cloned());

    Ok(BootPlan {
        expanded,
        root,
        arch,
        child_views,
        children,
        boot_assets,
        slots: expanded.slots.clone(),
        slot_templates: expanded.slot_templates.clone(),
    })
}
