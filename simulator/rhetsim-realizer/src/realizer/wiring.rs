//! Manifest-to-runtime wiring helpers used by the Realizer.

use super::*;

pub(super) fn qualify_ref(path: &DomainPath, reference: &str) -> String {
    path.qualify(reference).to_string()
}

pub(super) fn qualify_list(path: &DomainPath, references: &[String]) -> Vec<String> {
    references
        .iter()
        .map(|reference| qualify_ref(path, reference))
        .collect()
}

pub(super) fn qualify_bus(bus: &BusDesc, path: &DomainPath) -> BusDesc {
    let mut bus = bus.clone();
    match &mut bus {
        BusDesc::Mem {
            initiators,
            targets,
            ..
        } => {
            *initiators = qualify_list(path, initiators);
            for target in targets {
                target.unit = qualify_ref(path, &target.unit);
                if let Some(visible_to) = &mut target.visible_to {
                    *visible_to = qualify_list(path, visible_to);
                }
            }
        }
        BusDesc::Irq { connections, .. } => {
            for connection in connections {
                connection.from = qualify_ref(path, &connection.from);
                connection.to = qualify_ref(path, &connection.to);
            }
        }
        BusDesc::Data {
            producers,
            consumers,
            ..
        } => {
            *producers = qualify_list(path, producers);
            *consumers = qualify_list(path, consumers);
        }
        BusDesc::Sync { participants, .. } => {
            *participants = qualify_list(path, participants);
        }
        BusDesc::Reset { connections, .. } => {
            for connection in connections {
                connection.from = qualify_ref(path, &connection.from);
                connection.to = qualify_ref(path, &connection.to);
            }
        }
        BusDesc::Power { connections, .. } => {
            for connection in connections {
                connection.controller = qualify_ref(path, &connection.controller);
                connection.target = qualify_ref(path, &connection.target);
            }
        }
        BusDesc::Interconnect { nodes, .. } => {
            *nodes = qualify_list(path, nodes);
        }
    }
    bus
}

pub(super) fn collect_components(
    units: &[ExpandedUnit],
    domain_execution: &ExecutionBinding,
    catalog: &ComponentCatalog,
    path: &DomainPath,
    scope_plan: &ScopePlan,
) -> RhetResult<Vec<Component>> {
    let mut components = Vec::new();
    let mut singleton_seen: BTreeMap<String, UnitId> = BTreeMap::new();
    for unit in units {
        let id = path.qualify(&unit.id);
        let Some(class) = catalog.get(&unit.kind) else {
            return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                "unknown unit kind '{}' for '{}'",
                unit.kind, id
            )));
        };
        let binding =
            ExecutionBinding::resolve(*domain_execution, unit.execution, class.default_execution);
        if matches!(binding, ExecutionBinding::Passive) && class.caps.contains(UnitCaps::EXECUTABLE)
        {
            return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                "unit '{}' is executable but its execution binding is Passive",
                id
            )));
        }
        let scope = scope_plan.unit_scope(&id);
        let execution = ResolvedExecution {
            binding,
            scope,
            mode: scope
                .and_then(|sid| scope_plan.scope(sid))
                .map(|scope| scope.mode()),
        };
        if class.singleton {
            if let Some(previous) = singleton_seen.insert(class.kind.clone(), id.clone()) {
                return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "singleton component '{}' is instantiated more than once in a domain ('{}' and '{}')",
                    class.kind, previous, id
                )));
            }
        }
        components.push(Component {
            id,
            class_kind: class.kind.clone(),
            domain: path.clone(),
            singleton: class.singleton,
            execution,
        });
    }
    Ok(components)
}

/// Resolve a boundary/member domain reference (declared domain id) to its
/// canonical path. Domain ids are globally unique single segments; nested
/// domains only differ by the parent chain encoded in [`DomainPlan::path`].
fn resolve_domain_path(plans: &[DomainPlan<'_>], domain: &str) -> Option<DomainPath> {
    if let Some(plan) = plans.iter().find(|plan| plan.domain.id == domain) {
        return Some(plan.path.clone());
    }
    let path = DomainPath::new(domain);
    plans.iter().any(|plan| plan.path == path).then_some(path)
}

/// Bind each composite-owned child domain to the run gate exposed by its
/// owner unit in the parent domain (for example a PCIe endpoint composite).
pub(super) fn composite_domain_run_gates(
    expanded: &ExpandedManifest,
    plans: &[DomainPlan<'_>],
    domains: &[DomainRuntime],
) -> BTreeMap<DomainPath, Arc<dyn RunGate>> {
    let mut gates = BTreeMap::new();
    for boundary in &expanded.boundaries {
        if !boundary.owner.is_composite() {
            continue;
        }
        let Some(owner_unit) = boundary.owner_unit.as_deref() else {
            continue;
        };
        let [parent_side, child_side] = boundary.sides.as_slice() else {
            continue;
        };
        let Some(parent_path) = resolve_domain_path(plans, &parent_side.domain) else {
            continue;
        };
        let Some(child_path) = resolve_domain_path(plans, &child_side.domain) else {
            continue;
        };
        let Some(parent) = domains.iter().find(|domain| domain.path == parent_path) else {
            continue;
        };
        if !domains.iter().any(|domain| domain.path == child_path) {
            continue;
        }
        let unit_id = parent.path.qualify(owner_unit);
        let gate = parent.units.get(&unit_id).and_then(|unit| {
            unit.lock_or_recover()
                .capability_owned::<rhetsim_kit::unit::RunGateCapability>()
        });
        if let Some(gate) = gate {
            tracing::info!(
                target: "platform",
                "Composite '{}': bound run gate for domain '{}'",
                boundary.id,
                child_path.as_str()
            );
            gates.insert(child_path, gate);
        }
    }
    gates
}

/// 把 Manifest 中的 IRQ 连接接成 IrqLine。
///
/// `port` 缺省时取源单元声明中的第一个输出；`irq` 是目标控制器上的线号，
/// 必须显式声明，否则无法确定映射。
pub(super) fn wire_irq_buses(
    buses: &[BusDesc],
    unit_reg: &UnitRegistry,
    platform_buses: &mut BusSet,
    irq_router: &mut IrqRouter,
) -> RhetResult<()> {
    for bus_desc in buses {
        let BusDesc::Irq { id, connections } = bus_desc else {
            continue;
        };
        let mut bus = IrqBus::new(id.clone());
        for connection in connections {
            let Some(irq) = connection.irq else {
                return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "irq bus '{id}': connection {}->{} has no `irq` line",
                    connection.from, connection.to
                )));
            };
            let from = UnitId::new(connection.from.clone());
            let to = UnitId::new(connection.to.clone());

            let sink = unit_reg.get(&to).and_then(|unit| {
                unit.lock_or_recover()
                    .capability_owned::<rhetsim_kit::unit::IrqSinkCapability>()
            });
            let Some(sink) = sink else {
                return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "irq bus '{id}': sink '{}' does not expose an IrqSink",
                    connection.to
                )));
            };

            let port = connection.port.clone().or_else(|| {
                unit_reg.get(&from).and_then(|unit| {
                    unit.lock_or_recover()
                        .capability::<rhetsim_core::unit::IrqSourceDescsCapability>()?
                        .first()
                        .map(|desc| desc.name.clone())
                })
            });
            let Some(port) = port else {
                return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "irq bus '{id}': source '{}' has no irq source port",
                    connection.from
                )));
            };

            let line = IrqLine::new(Arc::clone(&sink), irq);
            irq_router.register_line(&from, &port, line);
            bus.connect(from, port, sink, irq);
        }
        platform_buses.irq_buses.insert(id.clone(), bus);
    }
    Ok(())
}

/// Register boundary side-view IRQ lines in the domain router.
///
/// Line-number semantics are controller-specific (PLIC starts at 1, GIC SPIs
/// at 32), so the range is left to the sink's raise/lower implementation.
pub(super) fn wire_boundary_irqs(
    views: &[BoundaryViewBinding],
    unit_reg: &UnitRegistry,
    irq_router: &mut IrqRouter,
) -> RhetResult<()> {
    for view in views {
        let (Some(irq), Some(sink_id)) = (view.irq, view.irq_sink.as_ref()) else {
            continue;
        };
        let sink = unit_reg.get(sink_id).and_then(|unit| {
            unit.lock_or_recover()
                .capability_owned::<rhetsim_kit::unit::IrqSinkCapability>()
        });
        let Some(sink) = sink else {
            return Err(rhetsim_core::error::RhetError::RealizeFailed(format!(
                "boundary view '{}': irq sink '{}' is not an IrqSink",
                view.view_id, sink_id
            )));
        };
        irq_router.register_line(&view.view_id, "irq", IrqLine::new(sink, irq));
    }
    Ok(())
}

/// Collect each domain's security world from the platform's security
/// boundary declarations. A domain that appears on two sides with different
/// worlds is an authoring error; domains without a declaration are Normal.
pub(super) fn domain_worlds(
    expanded: &ExpandedManifest,
    plans: &[DomainPlan<'_>],
) -> RhetResult<BTreeMap<DomainPath, SecurityWorld>> {
    let mut map = BTreeMap::new();
    for boundary in &expanded.boundaries {
        let Some(security) = &boundary.security else {
            continue;
        };
        for (index, side) in boundary.sides.iter().enumerate() {
            let world = SecurityWorld::from(security.worlds[index]);
            let Some(path) = resolve_domain_path(plans, &side.domain) else {
                return Err(RhetError::InvalidConfig(format!(
                    "security boundary '{}' side {} references unknown domain '{}'",
                    boundary.id,
                    if index == 0 { "a" } else { "b" },
                    side.domain
                )));
            };
            match map.entry(path.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(world);
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    if *entry.get() != world {
                        return Err(RhetError::InvalidConfig(format!(
                            "domain '{}' appears on security boundary sides with conflicting worlds",
                            path.as_str()
                        )));
                    }
                }
            }
        }
    }
    Ok(map)
}

/// 找到某个 unit 的 MemBus：优先显式 initiator，其次目标映射，最后单总线回退。
pub(super) fn find_bus_for_initiator(
    unit_id: &str,
    buses: &std::collections::BTreeMap<String, Arc<MemBus>>,
    bus_descs: &[BusDesc],
) -> Option<Arc<MemBus>> {
    for desc in bus_descs {
        if let BusDesc::Mem {
            id,
            initiators,
            targets,
            ..
        } = desc
        {
            if initiators.iter().any(|initiator| initiator == unit_id)
                || targets.iter().any(|target| target.unit == unit_id)
            {
                return buses.get(id).cloned();
            }
        }
    }
    if buses.len() == 1 {
        return buses.values().next().cloned();
    }
    None
}
