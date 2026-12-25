//! Shared expanded-document preparation and realization pipeline.
//!
//! Public `Realizer` entry points only prepare a validated
//! [`PreparedDocument`] and delegate to one [`RealizePipeline`] method. The
//! pipeline owns the common scope/boundary/shared-device planning so the
//! full-platform, reserved-domain, root-domain and child-domain routes do not
//! duplicate validation or assembly logic.

use super::*;

/// Validated expanded document plus optional author-manifest context.
pub(super) struct PreparedDocument {
    pub(super) expanded: ExpandedManifest,
    pub(super) author: Option<Manifest>,
}

/// One realization view over a prepared document.
pub(super) struct RealizePipeline<'a> {
    realizer: &'a Realizer,
    document: &'a PreparedDocument,
}

/// Expansion products shared by every realization route.
struct Stage<'a> {
    expanded: &'a ExpandedManifest,
    scope_plan: ScopePlan,
    plans: Vec<DomainPlan<'a>>,
    shared_plan: SharedPlan,
    world_map: BTreeMap<DomainPath, SecurityWorld>,
    services: SharedServices,
    boundary_set: BoundarySet,
}

impl Realizer {
    pub(super) fn prepare_author_document(
        &self,
        manifest: &Manifest,
    ) -> RhetResult<PreparedDocument> {
        let validator = Validator::new();
        let report = validator.validate_with_catalog(manifest, &self.catalog)?;
        if !report.is_ok() {
            return Err(RhetError::RealizeFailed(report.errors.join("; ")));
        }
        let expanded = Expander::new().expand_with_catalog(manifest, &self.catalog)?;
        let mut document = self.prepare_expanded_document(&expanded)?;
        document.author = Some(manifest.clone());
        Ok(document)
    }

    pub(super) fn prepare_expanded_document(
        &self,
        expanded: &ExpandedManifest,
    ) -> RhetResult<PreparedDocument> {
        let expanded = rhetsim_manifest::composite::expand_composites(expanded, &self.catalog)?;
        self.check_expanded_with_catalog(&expanded)?;
        Ok(PreparedDocument {
            expanded,
            author: None,
        })
    }

    pub(super) fn prepare_expanded_author_document(
        &self,
        expanded: &ExpandedManifest,
        author: &Manifest,
    ) -> RhetResult<PreparedDocument> {
        let mut document = self.prepare_expanded_document(expanded)?;
        document.author = Some(author.clone());
        Ok(document)
    }
}

impl<'a> RealizePipeline<'a> {
    pub(super) fn new(realizer: &'a Realizer, document: &'a PreparedDocument) -> Self {
        Self { realizer, document }
    }

    fn stage(&self, with_boundaries: bool) -> RhetResult<Stage<'a>> {
        let expanded = &self.document.expanded;
        let scope_plan = plan_scopes(expanded, &self.realizer.catalog)?;
        let plans = expanded.domain_plan()?;
        let shared_plan = SharedPlan::build(&plans, &self.realizer.catalog)?;
        let boundary_set = if with_boundaries {
            BoundarySet::build(expanded, &plans, self.realizer.timeline.clone())?
        } else {
            BoundarySet::default()
        };
        let world_map = domain_worlds(expanded, &plans)?;
        let services = SharedServices::new();
        boundary_set.publish_services(&services)?;
        Ok(Stage {
            expanded,
            scope_plan,
            plans,
            shared_plan,
            world_map,
            services,
            boundary_set,
        })
    }

    pub(super) fn realize_platform(
        &self,
        manifest_dir: &Path,
        reserved: &[DomainPath],
    ) -> RhetResult<Platform> {
        let Stage {
            expanded,
            scope_plan,
            plans,
            shared_plan,
            world_map,
            services,
            mut boundary_set,
        } = self.stage(true)?;
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let ctx = DomainRealizeContext {
            expanded,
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
        let mut domains = Vec::with_capacity(plans.len());
        for plan in &plans {
            if reserved.contains(&plan.path) {
                domains.push(reserved_domain(plan, &scope_plan, &shared_plan));
                continue;
            }
            let boot = if plan.path.is_root() {
                expanded.root_boot()
            } else {
                plan.domain.boot.as_ref()
            };
            let domain = self
                .realizer
                .realize_domain(plan, boot, &ctx, &mut out, &domains)?;
            domains.push(domain);
        }
        warnings.extend(boundary_set.bind_dma_buses(&domains, &|id| shared_plan.initiator_id(id)));
        let domain_run_gates = composite_domain_run_gates(expanded, &plans, &domains);
        boundary_set.arm()?;
        let dma_ports = boundary_set.dma_registry();
        let power = build_power_manager(expanded, &plans)?;
        let manifest = match &self.document.author {
            Some(manifest) => manifest.clone(),
            None => expanded.root_manifest().ok_or_else(|| {
                RhetError::RealizeFailed("expanded manifest has no root domain".to_string())
            })?,
        };
        let root_index = domains
            .iter()
            .position(|domain| domain.path.is_root())
            .ok_or_else(|| {
                RhetError::RealizeFailed("realized platform has no root domain".to_string())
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

    pub(super) fn realize_single_domain(
        &self,
        manifest_dir: &Path,
        path: Option<&DomainPath>,
        views: Vec<BootBoundaryView>,
    ) -> RhetResult<DomainRuntime> {
        let Stage {
            expanded,
            scope_plan,
            plans,
            shared_plan,
            world_map,
            services,
            mut boundary_set,
        } = self.stage(false)?;
        let plan = match path {
            Some(path) => plans
                .iter()
                .find(|plan| &plan.path == path)
                .ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "expanded manifest has no child domain '{}'",
                        path.as_str()
                    ))
                })?,
            None => plans
                .iter()
                .find(|plan| plan.path.is_root())
                .ok_or_else(|| {
                    RhetError::InvalidConfig("expanded manifest has no root domain".to_string())
                })?,
        };
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let bindings = views
            .into_iter()
            .map(BootBoundaryView::into_binding)
            .collect();
        let boot = if plan.path.is_root() {
            expanded.root_boot()
        } else {
            plan.domain.boot.as_ref()
        };
        let ctx = DomainRealizeContext {
            expanded,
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
        self.realizer
            .realize_domain_with_bindings(plan, boot, &ctx, &mut out, bindings, &[])
    }

    pub(super) fn realize_child_domains_for_boot(
        &self,
        manifest_dir: &Path,
        booted: &[DomainPath],
    ) -> RhetResult<ChildDomains> {
        let Stage {
            expanded,
            scope_plan,
            plans,
            shared_plan,
            world_map,
            services,
            mut boundary_set,
        } = self.stage(true)?;
        for path in booted {
            if path.is_root() || !plans.iter().any(|plan| &plan.path == path) {
                return Err(RhetError::InvalidConfig(format!(
                    "booted child domain '{}' is not a non-root domain",
                    path.as_str()
                )));
            }
        }
        let realized: Vec<DomainPlan<'_>> = plans
            .iter()
            .filter(|plan| !plan.path.is_root() && !booted.contains(&plan.path))
            .cloned()
            .collect();
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let ctx = DomainRealizeContext {
            expanded,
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
        let domains = self
            .realizer
            .realize_plans(&realized, None, &ctx, &mut out)?;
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
        let power = build_power_manager(expanded, &plans)?;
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

fn reserved_domain(
    plan: &DomainPlan<'_>,
    scope_plan: &ScopePlan,
    shared_plan: &SharedPlan,
) -> DomainRuntime {
    let scope = scope_plan.domain_scope(&plan.path);
    DomainRuntime {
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
        clock: resolve_domain_clock(plan, scope_plan),
        shared_devices: shared_plan
            .provider(&plan.path)
            .map(|provider| SharedDevicesBinding {
                provider: provider.clone(),
                hart_base: shared_plan.hart_base(&plan.path),
            }),
        shared_providers: Vec::new(),
        shared_timers: Vec::new(),
        components: Vec::new(),
        unrealized: false,
    }
}
