//! Realizer / Platform — Manifest → 运行时平台
//!
//! The realizer is the generic assembly path: memory targets are created
//! first, mapped into their `MemBus`es, then executable units are built from
//! the registry and given a `RealizeCtx`. Concrete component crates are
//! registered by the composition root (the CLI), so this crate stays free of
//! component dependencies.

use self::domain::{DomainRealizeContext, DomainRealizeOutputs};
use self::wiring::{composite_domain_run_gates, domain_worlds};
use crate::boundary_plan::{BoundarySet, BoundaryViewBinding};
use crate::dma_port::DmaPortRegistry;
use crate::power_manager::PowerManager;
use crate::power_plan::build_power_manager;
use crate::scope_plan::{plan_scopes, ScopePlan};
use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::bus::{
    data_bus::DataBus,
    interconnect_bus::InterconnectBus,
    irq_bus::{IrqBus, IrqRouter},
    mem_bus::{MemBus, OverlapPolicy},
    power_bus::PowerBus,
    reset_bus::ResetBus,
    sync_bus::SyncBus,
};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::host::HostMemory;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_core::mem_handle::UnitMemTarget;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::service::{HostMemoryService, MemTargetService, SharedServices};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{RealizeCtx, RunGate, Unit, UnitCaps, UnitId};
use rhetsim_kit::class::{ComponentClass, ComponentFactory};
use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundarySideId, Clock, Component, ComponentBuildCtx,
    ComponentCatalog, DomainClock, DomainPath, DomainPowerState, ExecutionBinding, ExecutionScope,
    PowerAction, PowerGrant, ResolvedExecution, ScopeId, ScopeOrigin, ScopedUnitRegistry,
    TraceSink,
};
use rhetsim_manifest::expanded::{DomainPlan, ExpandedManifest, ExpandedUnit};
use rhetsim_manifest::expander::Expander;
use rhetsim_manifest::manifest::{BootDesc, BusDesc, FidelityRequest, Manifest};
use rhetsim_manifest::validator::Validator;
use rhetsim_manifest::DomainView;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

mod domain;
mod hotplug;
mod platform_model;
mod wiring;
pub use hotplug::{HotplugDomainRequest, HotplugDomainRuntime};
pub use platform_model::*;

/// Realizer — 把 Manifest 转换为运行时 Platform
pub struct Realizer {
    /// Authoritative unit/memory class catalog.
    catalog: Arc<ComponentCatalog>,
    /// Deterministic clock injected into component build contexts.
    clock: Option<Clock>,
    /// Optional process-wide timeline injected into component build contexts.
    timeline: Option<TimelineHandle>,
    /// Optional trace sink injected into component build contexts.
    trace_sink: Option<Arc<dyn TraceSink>>,
    /// Explicit `-m` memory override; when set, boot DTB memory nodes are
    /// patched to this size (range-checked) instead of left untouched.
    memory_override: Option<u64>,
}

impl Realizer {
    /// Build a realizer from a component catalog; only catalog classes are
    /// available.
    pub fn with_catalog(catalog: Arc<ComponentCatalog>) -> Self {
        Self {
            catalog,
            clock: None,
            timeline: None,
            trace_sink: None,
            memory_override: None,
        }
    }

    /// Inject a deterministic clock into every component build context.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Record an explicit memory override for DTB memory-node patching.
    pub fn with_memory_override(mut self, size: Option<u64>) -> Self {
        self.memory_override = size;
        self
    }

    /// Inject the process-wide timeline into every component build context.
    pub fn with_timeline(mut self, timeline: TimelineHandle) -> Self {
        self.timeline = Some(timeline);
        self
    }

    /// Inject a trace sink into every component build context.
    pub fn with_trace_sink(mut self, sink: Arc<dyn TraceSink>) -> Self {
        self.trace_sink = Some(sink);
        self
    }

    fn class(&self, kind: &str) -> Option<&ComponentClass> {
        self.catalog.get(kind).map(|class| class.as_ref())
    }

    /// 组装平台；相对路径以当前目录为基准（兼容旧调用）。
    pub fn realize(&self, manifest: &Manifest) -> RhetResult<Platform> {
        self.realize_with_dir(manifest, Path::new(""))
    }

    /// 组装平台：内存目标 → Mem 总线 → 其余总线 → 单元 → realize()。
    pub fn realize_with_dir(
        &self,
        manifest: &Manifest,
        manifest_dir: &Path,
    ) -> RhetResult<Platform> {
        let validator = Validator::new();
        let report = validator.validate_with_catalog(manifest, &self.catalog)?;
        if !report.is_ok() {
            return Err(rhetsim_core::error::RhetError::RealizeFailed(
                report.errors.join("; "),
            ));
        }

        let expanded = Expander::new().expand_with_catalog(manifest, &self.catalog)?;
        self.realize_expanded_domains(&expanded, manifest_dir, Some(manifest))
    }

    fn check_expanded_with_catalog(&self, expanded: &ExpandedManifest) -> RhetResult<()> {
        let validator = Validator::new();
        let report = validator.validate_expanded_with_catalog(expanded, &self.catalog)?;
        if report.is_ok() {
            Ok(())
        } else {
            Err(rhetsim_core::error::RhetError::RealizeFailed(
                report.errors.join("; "),
            ))
        }
    }

    /// Realize one child domain using boundary side views already taken by
    /// the boot path.
    ///
    /// The regular child realization reserves booted domains and returns
    /// their views as [`BootBoundaryView`]. The active-child boot machine
    /// hands those views back here so memory targets, buses, IRQ wiring and
    /// `Unit::realize` still run through the generic catalog pipeline.
    pub fn realize_child_domain_with_views(
        &self,
        expanded: &ExpandedManifest,
        path: &DomainPath,
        manifest_dir: &Path,
        views: Vec<BootBoundaryView>,
    ) -> RhetResult<DomainRuntime> {
        if path.is_root() {
            return Err(rhetsim_core::error::RhetError::InvalidConfig(
                "realize_child_domain_with_views requires a non-root domain".to_string(),
            ));
        }
        let expanded = rhetsim_manifest::composite::expand_composites(expanded, &self.catalog)?;
        self.check_expanded_with_catalog(&expanded)?;
        let scope_plan = plan_scopes(&expanded, &self.catalog)?;
        let plans = expanded.domain_plan()?;
        let shared_plan = SharedPlan::build(&plans, &self.catalog)?;
        let plan = plans
            .iter()
            .find(|plan| &plan.path == path)
            .ok_or_else(|| {
                rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "expanded manifest has no child domain '{}'",
                    path.as_str()
                ))
            })?;
        let mut boundary_set = BoundarySet::default();
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let bindings = views
            .into_iter()
            .map(BootBoundaryView::into_binding)
            .collect();
        let boot = plan.domain.boot.as_ref();
        let services = SharedServices::new();
        boundary_set.publish_services(&services)?;
        let world_map = domain_worlds(&expanded, &plans)?;
        let ctx = DomainRealizeContext {
            expanded: &expanded,
            manifest_dir,
            scope_plan: &scope_plan,
            services: &services,
            shared_plan: &shared_plan,
            world_map: &world_map,
            slot_binding: None,
        };
        let mut out = DomainRealizeOutputs {
            fidelity: &mut fidelity,
            requested_fidelity: &mut requested_fidelity,
            warnings: &mut warnings,
            boundary_set: &mut boundary_set,
        };
        let domain =
            self.realize_domain_with_bindings(plan, boot, &ctx, &mut out, bindings, &[])?;
        Ok(domain)
    }

    /// Realize an expanded manifest, including child domains.
    pub fn realize_expanded(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
    ) -> RhetResult<Platform> {
        self.realize_expanded_domains(expanded, manifest_dir, None)
    }

    /// Realize an expanded manifest that was expanded from `author`, keeping
    /// the author context for platform metadata and asset synthesis.
    pub fn realize_expanded_author(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        author: &Manifest,
    ) -> RhetResult<Platform> {
        self.realize_expanded_domains(expanded, manifest_dir, Some(author))
    }

    /// Realize an expanded manifest while reserving adapter-owned domains
    /// (F1.12).
    ///
    /// Reserved domains are validated, keep their tree position, execution
    /// scope and power metadata, but are not realized here: the adapter
    /// (for DC-1, the x86 PCI host device) owns their runtime. Boundary side
    /// views are still built for non-reserved domains.
    pub fn realize_expanded_reserved(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        reserved: &[DomainPath],
    ) -> RhetResult<Platform> {
        let expanded = rhetsim_manifest::composite::expand_composites(expanded, &self.catalog)?;
        self.check_expanded_with_catalog(&expanded)?;
        let scope_plan = plan_scopes(&expanded, &self.catalog)?;
        let plans = expanded.domain_plan()?;
        let shared_plan = SharedPlan::build(&plans, &self.catalog)?;
        let world_map = domain_worlds(&expanded, &plans)?;
        let mut boundary_set = BoundarySet::build(&expanded, &plans, self.timeline.clone())?;
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let mut domains = Vec::with_capacity(plans.len());
        let services = SharedServices::new();
        boundary_set.publish_services(&services)?;
        let ctx = DomainRealizeContext {
            expanded: &expanded,
            manifest_dir,
            scope_plan: &scope_plan,
            services: &services,
            shared_plan: &shared_plan,
            world_map: &world_map,
            slot_binding: None,
        };
        let mut out = DomainRealizeOutputs {
            fidelity: &mut fidelity,
            requested_fidelity: &mut requested_fidelity,
            warnings: &mut warnings,
            boundary_set: &mut boundary_set,
        };
        for plan in &plans {
            if reserved.contains(&plan.path) {
                let scope = scope_plan.domain_scope(&plan.path);
                domains.push(DomainRuntime {
                    path: plan.path.clone(),
                    parent: plan.parent.clone(),
                    units: ScopedUnitRegistry::new(plan.path.clone()),
                    buses: BusSet::new(),
                    host_memory: BTreeMap::new(),
                    irq_router: IrqRouter::new(),
                    execution: ResolvedExecution {
                        binding: plan.execution,
                        scope,
                        mode: scope
                            .and_then(|sid| scope_plan.scope(sid))
                            .map(|scope| scope.mode()),
                    },
                    clock: resolve_domain_clock(plan, &scope_plan),
                    shared_devices: shared_plan.provider(&plan.path).map(|provider| {
                        SharedDevicesBinding {
                            provider: provider.clone(),
                            hart_base: shared_plan.hart_base(&plan.path),
                        }
                    }),
                    shared_providers: Vec::new(),
                    shared_timers: Vec::new(),
                    components: Vec::new(),
                    unrealized: false,
                });
                continue;
            }
            let boot = if plan.path.is_root() {
                expanded.root_boot()
            } else {
                plan.domain.boot.as_ref()
            };
            let domain = self.realize_domain(plan, boot, &ctx, &mut out, &domains)?;
            domains.push(domain);
        }
        warnings.extend(boundary_set.bind_dma_buses(&domains, &|id| shared_plan.initiator_id(id)));
        let domain_run_gates = composite_domain_run_gates(&expanded, &plans, &domains);
        boundary_set.arm()?;
        let dma_ports = boundary_set.dma_registry();
        let power = build_power_manager(&expanded, &plans)?;
        let manifest = expanded.root_manifest().ok_or_else(|| {
            rhetsim_core::error::RhetError::RealizeFailed(
                "expanded manifest has no root domain".to_string(),
            )
        })?;
        let root_index = domains
            .iter()
            .position(|domain| domain.path.is_root())
            .ok_or_else(|| {
                rhetsim_core::error::RhetError::RealizeFailed(
                    "realized platform has no root domain".to_string(),
                )
            })?;
        let mut platform = Platform {
            name: expanded.name.clone(),
            domains,
            root_index,
            scopes: scope_plan.into_scopes(),
            boundaries: boundary_set.into_boundaries(),
            dma_ports,
            power,
            boot: expanded.root_boot().cloned().unwrap_or_default(),
            manifest,
            expanded: expanded.clone(),
            fidelity,
            requested_fidelity,
            warnings,
            domain_run_gates,
            world_map,
            services,
        };
        platform.publish_power_states();
        Ok(platform)
    }

    /// Realize only the root domain for the boot path.
    ///
    /// Firmware boot owns the root execution loop directly, but device
    /// construction still goes through the same catalog/`Realizer` pipeline
    /// as every other document route: memory targets, buses, IRQ wiring and
    /// `Unit::realize` all happen here. Boundary side views and passive child
    /// domains are realized separately by [`Self::realize_child_domains_for_boot`].
    pub fn realize_root_domain(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
    ) -> RhetResult<DomainRuntime> {
        self.realize_root_domain_with_views(expanded, manifest_dir, Vec::new())
    }

    /// Realize the root domain together with its boundary side views.
    ///
    /// The boot path obtains root-side views from boundary planning and hands
    /// them back so the realizer registers, maps, wires and realizes them
    /// through the same generic pipeline as every other unit.
    pub fn realize_root_domain_with_views(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        views: Vec<BootBoundaryView>,
    ) -> RhetResult<DomainRuntime> {
        let expanded = rhetsim_manifest::composite::expand_composites(expanded, &self.catalog)?;
        self.check_expanded_with_catalog(&expanded)?;
        let scope_plan = plan_scopes(&expanded, &self.catalog)?;
        let plans = expanded.domain_plan()?;
        let shared_plan = SharedPlan::build(&plans, &self.catalog)?;
        let root = plans
            .iter()
            .find(|plan| plan.path.is_root())
            .ok_or_else(|| {
                rhetsim_core::error::RhetError::InvalidConfig(
                    "expanded manifest has no root domain".to_string(),
                )
            })?
            .clone();
        let mut boundary_set = BoundarySet::default();
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let bindings = views
            .into_iter()
            .map(BootBoundaryView::into_binding)
            .collect();
        let boot = expanded.root_boot();
        let services = SharedServices::new();
        boundary_set.publish_services(&services)?;
        let world_map = domain_worlds(&expanded, &plans)?;
        let ctx = DomainRealizeContext {
            expanded: &expanded,
            manifest_dir,
            scope_plan: &scope_plan,
            services: &services,
            shared_plan: &shared_plan,
            world_map: &world_map,
            slot_binding: None,
        };
        let mut out = DomainRealizeOutputs {
            fidelity: &mut fidelity,
            requested_fidelity: &mut requested_fidelity,
            warnings: &mut warnings,
            boundary_set: &mut boundary_set,
        };
        let domain =
            self.realize_domain_with_bindings(&root, boot, &ctx, &mut out, bindings, &[])?;
        Ok(domain)
    }

    /// Realize every non-root domain without realizing the root.
    ///
    /// The whole expanded document is validated against this realizer's
    /// catalog first, so Passive domains with executable units and
    /// cross-domain references fail here. Root units are never built; the
    /// boot path owns the root runtime through [`rhetsim_manifest::DomainView`].
    /// Boundary side views in child domains are registered normally; root
    /// side views and the boundary/PowerManager metadata are returned for
    /// the boot machine to install.
    pub fn realize_child_domains(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
    ) -> RhetResult<ChildDomains> {
        self.realize_child_domains_for_boot(expanded, manifest_dir, &[])
    }

    /// Realize child domains while reserving `booted` domains for the boot
    /// machine (F1.9).
    ///
    /// Booted domains are validated but not built. Their child-side boundary
    /// views are taken out of the boundary set and returned in
    /// [`ChildDomains::boot_domains`], so the boot machine can install them
    /// without realizing the domain twice.
    pub fn realize_child_domains_for_boot(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        booted: &[DomainPath],
    ) -> RhetResult<ChildDomains> {
        let expanded = rhetsim_manifest::composite::expand_composites(expanded, &self.catalog)?;
        self.check_expanded_with_catalog(&expanded)?;
        let scope_plan = plan_scopes(&expanded, &self.catalog)?;
        let plans = expanded.domain_plan()?;
        let shared_plan = SharedPlan::build(&plans, &self.catalog)?;
        for path in booted {
            if path.is_root() || !plans.iter().any(|plan| &plan.path == path) {
                return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "booted child domain '{}' is not a non-root domain",
                    path.as_str()
                )));
            }
        }
        let mut boundary_set = BoundarySet::build(&expanded, &plans, self.timeline.clone())?;
        let realized: Vec<DomainPlan<'_>> = plans
            .iter()
            .filter(|plan| !plan.path.is_root() && !booted.contains(&plan.path))
            .cloned()
            .collect();

        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let services = SharedServices::new();
        boundary_set.publish_services(&services)?;
        let world_map = domain_worlds(&expanded, &plans)?;
        let ctx = DomainRealizeContext {
            expanded: &expanded,
            manifest_dir,
            scope_plan: &scope_plan,
            services: &services,
            shared_plan: &shared_plan,
            world_map: &world_map,
            slot_binding: None,
        };
        let mut out = DomainRealizeOutputs {
            fidelity: &mut fidelity,
            requested_fidelity: &mut requested_fidelity,
            warnings: &mut warnings,
            boundary_set: &mut boundary_set,
        };
        let domains = self.realize_plans(&realized, None, &ctx, &mut out)?;
        warnings.extend(boundary_set.bind_dma_buses(&domains, &|id| shared_plan.initiator_id(id)));

        let mut boot_domains = Vec::new();
        for plan in plans.iter().filter(|plan| booted.contains(&plan.path)) {
            let boundary_views = boundary_set
                .take_bindings(&plan.path)
                .into_iter()
                .map(BootBoundaryView::from_binding)
                .collect();
            let scope = scope_plan.domain_scope(&plan.path);
            boot_domains.push(ChildBootDomain {
                path: plan.path.clone(),
                parent: plan.parent.clone(),
                execution: ResolvedExecution {
                    binding: plan.execution,
                    scope,
                    mode: scope
                        .and_then(|id| scope_plan.scope(id))
                        .map(|scope| scope.mode()),
                },
                boundary_views,
            });
        }

        let root_views = boundary_set
            .take_bindings(&DomainPath::root())
            .into_iter()
            .map(BootBoundaryView::from_binding)
            .collect();
        let dma_ports = boundary_set.dma_registry();
        let boundaries = boundary_set.into_boundaries();
        let power = build_power_manager(&expanded, &plans)?;

        Ok(ChildDomains {
            domains,
            boot_domains,
            scopes: scope_plan.into_scopes(),
            root_views,
            boundaries,
            dma_ports,
            power,
            fidelity,
            requested_fidelity,
            warnings,
        })
    }
}
