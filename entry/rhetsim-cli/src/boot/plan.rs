//! Boot plan: resolve root/child views, assets and reserved child runtimes.

use crate::composition::catalog::catalog;
use rhetsim_cpu_profile::CpuArch;
use rhetsim_kit::{Clock, ExecutionBinding};
use rhetsim_manifest::{BootAssetPlan, DomainView, ExpandedManifest};
use rhetsim_realizer::{ChildDomains, Realizer};
use std::path::Path;
use std::sync::Arc;

/// Detect the CPU architecture of the root domain, if it declares CPU units.
pub(crate) fn detect_root_arch(view: &DomainView<'_>) -> Result<Option<CpuArch>, String> {
    let mut found: Option<CpuArch> = None;
    for unit in view.units() {
        let Some(arch) = CpuArch::from_unit_kind(&unit.kind) else {
            continue;
        };
        match found {
            None => found = Some(arch),
            Some(existing) if existing != arch => {
                return Err(format!(
                    "boot domain mixes CPU architectures '{}' and '{}'",
                    existing.name(),
                    arch.name()
                ));
            }
            Some(_) => {}
        }
    }
    Ok(found)
}

/// Validate root requirements and resolve the boot architecture.
pub(crate) fn validate_root(
    view: &DomainView<'_>,
    arch: Option<CpuArch>,
) -> Result<CpuArch, String> {
    match arch {
        Some(CpuArch::Riscv) | None => {
            validate_riscv_root(view)?;
            Ok(CpuArch::Riscv)
        }
        Some(other) => Err(format!(
            "boot for CPU architecture '{}' is not implemented yet",
            other.name()
        )),
    }
}

fn validate_riscv_root(view: &DomainView<'_>) -> Result<(), String> {
    for kind in [
        "rhetsim-mem-dram",
        "rhetsim-intc-clint",
        "rhetsim-intc-plic",
    ] {
        if view.first_of_kind(kind).is_none() {
            return Err(format!("boot requires a {kind} unit"));
        }
    }
    let root_cpu = view.units_of_kind("rhetsim-cpu-riscv").next().is_some();
    let shared_child_cpu = view.expanded().domains.iter().any(|domain| {
        domain.parent.is_some()
            && domain.shared_devices.is_some()
            && domain
                .units
                .iter()
                .any(|unit| unit.kind == "rhetsim-cpu-riscv")
    });
    if !root_cpu && !shared_child_cpu {
        return Err("boot requires at least one rhetsim-cpu-riscv unit".to_string());
    }
    Ok(())
}

pub(crate) struct BootPlan<'a> {
    pub(crate) root: DomainView<'a>,
    /// Kept for preflight tests.
    #[allow(dead_code)]
    pub(crate) child_views: Vec<DomainView<'a>>,
    /// Kept for preflight tests.
    #[allow(dead_code)]
    pub(crate) children: ChildDomains,
    pub(crate) boot_assets: BootAssetPlan,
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

    let mut detected_arch = detect_root_arch(&root)?;
    for plan in plans.iter().filter(|plan| !plan.path.is_root()) {
        let child = DomainView::at(expanded, &plan.path)
            .map_err(|error| format!("invalid domain tree: {error}"))?;
        let child_arch = detect_root_arch(&child)?;
        match (detected_arch, child_arch) {
            (None, Some(arch)) => detected_arch = Some(arch),
            (Some(existing), Some(arch)) if existing != arch => {
                return Err(format!(
                    "boot domains mix CPU architectures '{}' and '{}'",
                    existing.name(),
                    arch.name()
                ));
            }
            _ => {}
        }
    }
    validate_root(&root, detected_arch)?;

    let boot_assets = rhetsim_manifest::plan_boot_assets(
        expanded,
        manifest_dir,
        &catalog().map_err(|error| format!("component catalog: {error}"))?,
    )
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
        let catalog = catalog()?;
        let realizer = Realizer::with_catalog(Arc::new(catalog)).with_clock(Clock::manual());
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
        root,
        child_views,
        children,
        boot_assets,
    })
}
