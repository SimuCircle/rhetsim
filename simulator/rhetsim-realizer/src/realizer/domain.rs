//! Core domain assembly pipeline for the Realizer.

use super::wiring::*;
use super::*;
use crate::boot_prepare::{prepare_boot_context, BootContextRequest};

pub(super) struct DomainRealizeContext<'a> {
    pub(super) expanded: &'a ExpandedManifest,
    pub(super) manifest_dir: &'a Path,
    pub(super) scope_plan: &'a ScopePlan,
    pub(super) services: &'a SharedServices,
    pub(super) shared_plan: &'a SharedPlan,
    pub(super) world_map: &'a BTreeMap<DomainPath, SecurityWorld>,
    /// When realizing an H2 child domain, prepare slot-capable units with the
    /// slot's fixed resources before their realize pass.
    pub(super) slot_binding: Option<rhetsim_core::unit::SlotBinding>,
}

pub(super) struct DomainRealizeOutputs<'a> {
    pub(super) fidelity: &'a mut BTreeMap<String, FidelityLevel>,
    pub(super) requested_fidelity: &'a mut BTreeMap<String, Option<FidelityRequest>>,
    pub(super) warnings: &'a mut Vec<String>,
    pub(super) boundary_set: &'a mut BoundarySet,
}

impl Realizer {
    pub(super) fn realize_plans(
        &self,
        plans: &[DomainPlan<'_>],
        root_boot: Option<&BootDesc>,
        ctx: &DomainRealizeContext<'_>,
        out: &mut DomainRealizeOutputs<'_>,
    ) -> RhetResult<Vec<DomainRuntime>> {
        let mut domains = Vec::with_capacity(plans.len());
        for plan in plans {
            let boot = if plan.path.is_root() {
                root_boot
            } else {
                plan.domain.boot.as_ref()
            };
            let domain = self.realize_domain(plan, boot, ctx, out, &domains)?;
            domains.push(domain);
        }
        Ok(domains)
    }

    pub(super) fn realize_expanded_domains(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        author: Option<&Manifest>,
    ) -> RhetResult<Platform> {
        let expanded = rhetsim_manifest::composite::expand_composites(expanded, &self.catalog)?;
        self.check_expanded_with_catalog(&expanded)?;
        let scope_plan = plan_scopes(&expanded, &self.catalog)?;
        let plans = expanded.domain_plan()?;
        let shared_plan = SharedPlan::build(&plans, &self.catalog)?;
        let mut boundary_set = BoundarySet::build(&expanded, &plans, self.timeline.clone())?;
        let world_map = domain_worlds(&expanded, &plans)?;
        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = scope_plan.warnings().to_vec();
        let root_boot = expanded.root_boot();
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
        let domains = self.realize_plans(&plans, root_boot, &ctx, &mut out)?;
        warnings.extend(boundary_set.bind_dma_buses(&domains, &|id| shared_plan.initiator_id(id)));
        let domain_run_gates = composite_domain_run_gates(&expanded, &plans, &domains);
        boundary_set.arm()?;
        let dma_ports = boundary_set.dma_registry();
        let power = build_power_manager(&expanded, &plans)?;

        let manifest = match author {
            Some(manifest) => manifest.clone(),
            None => expanded.root_manifest().ok_or_else(|| {
                rhetsim_core::error::RhetError::RealizeFailed(
                    "expanded manifest has no root domain".to_string(),
                )
            })?,
        };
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

    pub(super) fn realize_domain(
        &self,
        plan: &DomainPlan<'_>,
        boot: Option<&BootDesc>,
        ctx: &DomainRealizeContext<'_>,
        out: &mut DomainRealizeOutputs<'_>,
        prior_domains: &[DomainRuntime],
    ) -> RhetResult<DomainRuntime> {
        let boundary_views = out.boundary_set.take_bindings(&plan.path);
        self.realize_domain_with_bindings(plan, boot, ctx, out, boundary_views, prior_domains)
    }

    pub(super) fn realize_domain_with_bindings(
        &self,
        plan: &DomainPlan<'_>,
        domain_boot: Option<&BootDesc>,
        ctx: &DomainRealizeContext<'_>,
        out: &mut DomainRealizeOutputs<'_>,
        mut boundary_views: Vec<BoundaryViewBinding>,
        prior_domains: &[DomainRuntime],
    ) -> RhetResult<DomainRuntime> {
        let expanded = ctx.expanded;
        let manifest_dir = ctx.manifest_dir;
        let scope_plan = ctx.scope_plan;
        let services = ctx.services;
        let shared_plan = ctx.shared_plan;
        let world_map = ctx.world_map;
        let fidelity = &mut *out.fidelity;
        let requested_fidelity = &mut *out.requested_fidelity;
        let warnings = &mut *out.warnings;
        let boundary_set = &mut *out.boundary_set;
        let domain = plan.domain;
        let path = &plan.path;
        for desc in &domain.units {
            if self.class(&desc.kind).is_none() {
                return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "unknown unit kind '{}' for '{}'",
                    desc.kind,
                    path.qualify(&desc.id)
                )));
            }
        }
        let world = world_map.get(path).copied().unwrap_or_default();
        let shared_binding = shared_plan
            .provider(path)
            .map(|provider| SharedDevicesBinding {
                provider: provider.clone(),
                hart_base: shared_plan.hart_base(path),
            });
        let provider_runtime = match &shared_binding {
            Some(binding) => Some(
                prior_domains
                    .iter()
                    .find(|runtime| runtime.path == binding.provider)
                    .ok_or_else(|| {
                        rhetsim_core::error::RhetError::RealizeFailed(format!(
                            "domain '{}': shared-device provider '{}' is not realized",
                            path.as_str(),
                            binding.provider.as_str()
                        ))
                    })?,
            ),
            None => None,
        };
        let shared_providers = provider_runtime
            .map(shared_irq_providers)
            .unwrap_or_default();
        let shared_timers = provider_runtime
            .map(shared_timer_sources)
            .unwrap_or_default();
        let dram_base = {
            let view = DomainView::at(expanded, path)?;
            crate::boot_plan::domain_dram(&view, &self.catalog).0
        };
        // Every component observes the single scheduler-owned simulation
        // clock. Domain ratio/frequency declarations remain metadata in
        // `DomainRuntime::clock`; they never create an unadvanced clock.
        let component_clock = self.clock.clone();
        let boundary_nodes: Vec<crate::boot_prepare::BoundaryDtNode<'_>> = if path.is_root() {
            boundary_views
                .iter()
                .map(|view| crate::boot_prepare::BoundaryDtNode {
                    base: view.window_base,
                    size: view.window_size,
                    irq: view.irq,
                    irq_parent: view.irq_sink.as_ref().map(|id| id.as_str()),
                    boundary_id: &view.boundary_id,
                    side: view.side.name(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let boot_ctx = domain_boot
            .map(|desc| {
                prepare_boot_context(BootContextRequest {
                    expanded,
                    path,
                    boot: desc,
                    manifest_dir,
                    dram_base,
                    boundary_nodes: &boundary_nodes,
                    catalog: &self.catalog,
                    memory_override: self.memory_override,
                })
            })
            .transpose()?;
        let buses_desc = domain
            .buses
            .iter()
            .map(|bus| qualify_bus(bus, path))
            .collect::<Vec<_>>();

        // Resolve the requested fidelity for every declared unit. Unknown kinds
        // are reported by the assembly phase below.
        for desc in &domain.units {
            let id = path.qualify(&desc.id);
            requested_fidelity.insert(id.to_string(), desc.fidelity);
            if let Some(class) = self.class(&desc.kind) {
                fidelity.insert(
                    id.to_string(),
                    crate::fidelity::resolve_fidelity(
                        &id.to_string(),
                        &desc.kind,
                        desc.fidelity,
                        &class.fidelities,
                        warnings,
                    )?,
                );
            }
        }

        // 1. 内存目标。
        let mut mem_targets: HashMap<String, Arc<dyn MemTarget>> = HashMap::new();
        let mut host_memory: BTreeMap<String, Arc<dyn HostMemory>> = BTreeMap::new();
        for desc in &domain.units {
            let class = self.class(&desc.kind).ok_or_else(|| {
                rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "unknown unit kind '{}' for '{}'",
                    desc.kind,
                    path.qualify(&desc.id)
                ))
            })?;
            let id = path.qualify(&desc.id);
            let level = fidelity.get(id.as_str()).copied().unwrap_or_default();
            let ComponentFactory::Memory(factory) = class.factory_for(level) else {
                continue;
            };
            let ctx = ComponentBuildCtx {
                id: &id,
                domain: path,
                kind: &desc.kind,
                config: &desc.config,
                backend: desc.backend,
                timing: desc.timing,
                fidelity: level,
                manifest_dir,
                boot: boot_ctx.as_ref(),
                mem_bus: None,
                world,
                function_reset: None,
                clock: component_clock.clone(),
                timeline: self.timeline.clone(),
                trace_sink: self.trace_sink.clone(),
                services: services.clone(),
            };
            let built = factory(&ctx)?;
            services.replace(
                format!("mem_target:{id}"),
                Arc::new(MemTargetService(built.target.clone()))
                    as Arc<dyn std::any::Any + Send + Sync>,
            )?;
            if let Some(host) = built.host.clone() {
                services.replace(
                    format!("host_memory:{id}"),
                    Arc::new(HostMemoryService(host.clone()))
                        as Arc<dyn std::any::Any + Send + Sync>,
                )?;
                host_memory.insert(id.to_string(), host);
            }
            mem_targets.insert(id.to_string(), built.target);
        }

        // 2. 非可执行（addressable）单元。它们不依赖 MemBus，先建出来，
        //    以便把 MemTarget 句柄映射进总线。
        let mut unit_reg = UnitRegistry::new();
        // Realize non-executable units first, in declaration order, so devices
        // can attach to their host machine core before executable units load
        // firmware/kernels or finish machine setup.
        let mut realize_order: Vec<UnitId> = Vec::new();
        for desc in &domain.units {
            let id = path.qualify(&desc.id);
            let class = self.class(&desc.kind).ok_or_else(|| {
                rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "unknown unit kind '{}' for '{}'",
                    desc.kind, id
                ))
            })?;
            let level = fidelity.get(id.as_str()).copied().unwrap_or_default();
            let ComponentFactory::Unit(factory) = class.factory_for(level) else {
                continue;
            };
            if class.caps.contains(UnitCaps::EXECUTABLE) {
                continue;
            }
            let ctx = ComponentBuildCtx {
                id: &id,
                domain: path,
                kind: &desc.kind,
                config: &desc.config,
                backend: desc.backend,
                timing: desc.timing,
                fidelity: level,
                manifest_dir,
                boot: boot_ctx.as_ref(),
                mem_bus: None,
                world,
                function_reset: Some(boundary_set.function_reset_registry()),
                clock: component_clock.clone(),
                timeline: self.timeline.clone(),
                trace_sink: self.trace_sink.clone(),
                services: services.clone(),
            };
            let mut unit = factory(&ctx)?;
            if let Some(protocol) =
                unit.capability_mut::<rhetsim_kit::unit::BootProtocolCapability>()
            {
                if let Some(boot_ctx) = boot_ctx.as_ref() {
                    protocol.prepare_boot(boot_ctx)?;
                }
            }
            realize_order.push(unit_reg.register(unit));
        }

        // 2b. Boundary side views are runtime-only units. Register them so
        //     the window mapping below and the realize pass can see them.
        for binding in &mut boundary_views {
            let Some(unit) = binding.unit.take() else {
                continue;
            };
            let view_unit_id = unit_reg.try_register_shared(unit).map_err(|error| {
                rhetsim_core::error::RhetError::RealizeFailed(format!(
                    "boundary view '{}': {error}",
                    binding.view_id
                ))
            })?;
            realize_order.push(view_unit_id);
            let unit = unit_reg.get(&binding.view_id).ok_or_else(|| {
                rhetsim_core::error::RhetError::RealizeFailed(format!(
                    "boundary view '{}' was not registered",
                    binding.view_id
                ))
            })?;
            mem_targets.insert(
                binding.view_id.to_string(),
                Arc::new(UnitMemTarget::new(unit)) as Arc<dyn MemTarget>,
            );
        }

        // 3. Mem 总线：内存目标和 addressable 单元句柄。
        let mut buses = BusSet::new();
        let mut shared_bus_copied = false;
        for bus_desc in &buses_desc {
            if let BusDesc::Mem {
                id,
                overlap,
                targets,
                ..
            } = bus_desc
            {
                let policy = if *overlap {
                    OverlapPolicy::Shadow
                } else {
                    OverlapPolicy::Strict
                };
                let mut bus = MemBus::with_overlap_policy(id.clone(), policy);
                for target_desc in targets {
                    let memory_target = mem_targets.contains_key(&target_desc.unit)
                        || domain.units.iter().any(|desc| {
                            path.qualify(&desc.id).as_str() == target_desc.unit
                                && self.class(&desc.kind).is_some_and(|class| {
                                    class.category == rhetsim_kit::class::ComponentCategory::Memory
                                })
                        });
                    let target = mem_targets.get(&target_desc.unit).cloned().or_else(|| {
                        let unit = unit_reg.get(&UnitId::new(target_desc.unit.clone()))?;
                        let addressable = unit
                            .lock_or_recover()
                            .capability::<rhetsim_kit::unit::MemTargetCapability>()
                            .is_some();
                        addressable.then(|| {
                            Arc::new(UnitMemTarget::new(Arc::clone(&unit))) as Arc<dyn MemTarget>
                        })
                    });
                    match target {
                        Some(target) => {
                            let attrs = if memory_target {
                                MemAttrs::rw()
                            } else {
                                MemAttrs::rw().without_dma()
                            };
                            let visible_to = match &target_desc.visible_to {
                                Some(names) => {
                                    let ids = names
                                        .iter()
                                        .map(|name| {
                                            shared_plan.initiator_id(name).ok_or_else(|| {
                                                rhetsim_core::error::RhetError::InvalidConfig(
                                                    format!(
                                                        "mem bus '{id}': target '{}' visible_to references unknown unit '{name}'",
                                                        target_desc.unit
                                                    ),
                                                )
                                            })
                                        })
                                        .collect::<rhetsim_core::error::RhetResult<Vec<u32>>>()?;
                                    Some(ids)
                                }
                                None => None,
                            };
                            bus.map(Arc::clone(&target), target_desc.base, attrs, visible_to)
                                .map_err(|error| {
                                    rhetsim_core::error::RhetError::InvalidConfig(format!(
                                        "mem bus '{id}': map '{}' at 0x{:x}: {error}",
                                        target_desc.unit, target_desc.base
                                    ))
                                })?;
                        }
                        None => {
                            return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                                "mem bus '{id}': target '{}' is not a registered memory or addressable unit",
                                target_desc.unit
                            )));
                        }
                    }
                }
                for view in boundary_views.iter().filter(|view| view.bus == *id) {
                    let target =
                        mem_targets
                            .get(view.view_id.as_str())
                            .cloned()
                            .ok_or_else(|| {
                                rhetsim_core::error::RhetError::RealizeFailed(format!(
                                    "boundary view '{}': window target is missing",
                                    view.view_id
                                ))
                            })?;
                    bus.map(target, view.window_base, MemAttrs::rw(), None)?;
                }
                if let Some(provider) = provider_runtime {
                    if !shared_bus_copied {
                        copy_shared_mappings(provider, &mut bus)?;
                        shared_bus_copied = true;
                    }
                }
                buses.mem_buses.insert(id.clone(), Arc::new(bus));
            }
        }
        if let Some(provider) = provider_runtime {
            if !shared_bus_copied {
                let mut bus = MemBus::new(format!("{}.shared", path.as_str()));
                copy_shared_mappings(provider, &mut bus)?;
                buses.mem_buses.insert(bus.id.clone(), Arc::new(bus));
            }
        }

        // 4. 其余总线。IRQ 总线在单元创建后接线；PCIe 端点通过注册表挂载。
        let mut irq_router = IrqRouter::new();
        for bus_desc in &buses_desc {
            match bus_desc {
                BusDesc::Mem { .. } => {}
                // IRQ buses are wired after the units exist (sinks/sources).
                BusDesc::Irq { .. } => {}
                BusDesc::Sync {
                    id,
                    participants,
                    time_quantum_ns,
                } => {
                    let mut bus = SyncBus::new(id.clone(), *time_quantum_ns);
                    for participant in participants {
                        bus.add_participant(UnitId::new(participant.clone()));
                    }
                    buses.sync_buses.insert(id.clone(), bus);
                }
                BusDesc::Reset { id, .. } => {
                    buses
                        .reset_buses
                        .insert(id.clone(), ResetBus::new(id.clone()));
                }
                BusDesc::Power { id, .. } => {
                    buses
                        .power_buses
                        .insert(id.clone(), PowerBus::new(id.clone()));
                }
                BusDesc::Data { id, .. } => {
                    buses
                        .data_buses
                        .insert(id.clone(), DataBus::new(id.clone()));
                }
                BusDesc::Interconnect { id, addr_mode, .. } => {
                    let bus = match addr_mode.as_str() {
                        "windowed" => InterconnectBus::new_windowed(id.clone()),
                        _ => InterconnectBus::new_unified(id.clone()),
                    };
                    buses.interconnect_buses.insert(id.clone(), bus);
                }
            }
        }

        // 5. 可执行单元（需要 MemBus 注入）。
        for desc in &domain.units {
            let id = path.qualify(&desc.id);
            let class = self.class(&desc.kind).ok_or_else(|| {
                rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "unknown unit kind '{}' for '{}'",
                    desc.kind, id
                ))
            })?;
            if !class.caps.contains(UnitCaps::EXECUTABLE) {
                continue;
            }
            let level = fidelity.get(id.as_str()).copied().unwrap_or_default();
            let ComponentFactory::Unit(factory) = class.factory_for(level) else {
                continue;
            };
            let mem_bus = find_bus_for_initiator(id.as_str(), &buses.mem_buses, &buses_desc);
            let ctx = ComponentBuildCtx {
                id: &id,
                domain: path,
                kind: &desc.kind,
                config: &desc.config,
                backend: desc.backend,
                timing: desc.timing,
                fidelity: level,
                manifest_dir,
                boot: boot_ctx.as_ref(),
                mem_bus,
                world,
                function_reset: Some(boundary_set.function_reset_registry()),
                clock: component_clock.clone(),
                timeline: self.timeline.clone(),
                trace_sink: self.trace_sink.clone(),
                services: services.clone(),
            };
            let mut unit = factory(&ctx)?;
            if let Some(protocol) =
                unit.capability_mut::<rhetsim_kit::unit::BootProtocolCapability>()
            {
                if let Some(boot_ctx) = boot_ctx.as_ref() {
                    protocol.prepare_boot(boot_ctx)?;
                }
            }
            realize_order.push(unit_reg.register(unit));
        }

        // 5b. Publish memory-target/host-memory services for Unit-based
        //     memory classes (and any other addressable unit exposing them),
        //     matching the service contract of legacy Memory factories.
        for id in unit_reg.all_ids() {
            let Some(unit) = unit_reg.get(&id) else {
                continue;
            };
            let (has_target, host) = {
                let guard = unit.lock_or_recover();
                (
                    guard
                        .capability::<rhetsim_kit::unit::MemTargetCapability>()
                        .is_some(),
                    guard.capability_owned::<rhetsim_core::unit::HostMemoryCapability>(),
                )
            };
            if has_target {
                services.replace(
                    format!("mem_target:{id}"),
                    Arc::new(MemTargetService(
                        Arc::new(UnitMemTarget::new(Arc::clone(&unit))) as Arc<dyn MemTarget>,
                    )) as Arc<dyn std::any::Any + Send + Sync>,
                )?;
            }
            if let Some(host) = host {
                services.replace(
                    format!("host_memory:{id}"),
                    Arc::new(HostMemoryService(host)) as Arc<dyn std::any::Any + Send + Sync>,
                )?;
            }
        }

        // 6. IRQ 接线（需要单元存在后取得 sink/source）。
        wire_irq_buses(&buses_desc, &unit_reg, &mut buses, &mut irq_router)?;
        wire_boundary_irqs(&boundary_views, &unit_reg, &mut irq_router)?;
        boundary_set.bind_irq_domain_routes(path, &unit_reg)?;
        boundary_set.bind_external_irqs(path, &unit_reg)?;

        // 7. 让本域的每个单元完成 realize：先按声明顺序让非可执行设备完成
        //    attach，再让可执行单元（机器核）完成启动收尾。
        let mut hart_ids: BTreeMap<String, u32> = BTreeMap::new();
        {
            let mut next_hart = shared_binding
                .as_ref()
                .map(|binding| binding.hart_base)
                .unwrap_or(0);
            for desc in &domain.units {
                let qualified = path.qualify(&desc.id).to_string();
                if self
                    .class(&desc.kind)
                    .is_some_and(|class| class.caps.contains(UnitCaps::EXECUTABLE))
                {
                    hart_ids.insert(qualified, next_hart);
                    next_hart += 1;
                }
            }
        }
        for id in realize_order {
            if let Some(unit) = unit_reg.get(&id) {
                let mem_bus = find_bus_for_initiator(id.as_str(), &buses.mem_buses, &buses_desc);
                let mut guard = unit.lock_or_recover();
                if let Some(binding) = ctx.slot_binding {
                    if let Some(endpoint) =
                        guard.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
                    {
                        endpoint.prepare_slot(&binding)?;
                    }
                }
                let mut ctx = RealizeCtx {
                    hart_id: hart_ids.get(id.as_str()).copied(),
                    initiator_id: shared_plan
                        .initiator_id(id.as_str())
                        .or_else(|| hart_ids.get(id.as_str()).copied())
                        .unwrap_or(0),
                    mem_bus,
                    dma_ports: Some(boundary_set.dma_registry()),
                    translation_domains: Some(boundary_set.translation_registry()),
                    irq_domains: Some(boundary_set.irq_domain_registry()),
                    irq_router: &mut irq_router,
                    registry: &unit_reg,
                    shared_providers: &shared_providers,
                    shared_timers: &shared_timers,
                    world,
                };
                guard.realize(&mut ctx)?;
            }
        }
        for id in unit_reg.all_ids() {
            let Some(unit) = unit_reg.get(&id) else {
                continue;
            };
            let host = unit
                .lock_or_recover()
                .capability_owned::<rhetsim_core::unit::HostMemoryCapability>();
            if let Some(host) = host {
                host_memory.insert(id.to_string(), host);
            }
        }

        boundary_set.attach_external_buses_for_domain(path, &buses.mem_buses)?;
        let components = collect_components(
            &domain.units,
            &plan.execution,
            &self.catalog,
            path,
            scope_plan,
        )?;
        let scope = scope_plan.domain_scope(path);
        Ok(DomainRuntime {
            path: path.clone(),
            parent: plan.parent.clone(),
            units: ScopedUnitRegistry::from_registry(path.clone(), unit_reg),
            buses,
            host_memory,
            irq_router,
            execution: ResolvedExecution {
                binding: plan.execution,
                scope,
                mode: scope
                    .and_then(|sid| scope_plan.scope(sid))
                    .map(|scope| scope.mode()),
            },
            clock: resolve_domain_clock(plan, scope_plan),
            shared_devices: shared_binding,
            shared_providers,
            shared_timers,
            components,
            unrealized: false,
        })
    }
}
