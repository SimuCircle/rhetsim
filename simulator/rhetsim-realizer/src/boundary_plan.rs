//! Boundary planning: turn expanded boundary declarations into runtime
//! boundary objects and per-domain side-view bindings.
//!
//! Side views are runtime-only units.  They are not inserted into the
//! expanded manifest, so `DomainView`, boot preflight and `--list-domains`
//! keep describing the authored topology.

use crate::boundary_channel::{ChannelBoundary, ChannelBuild, DeclarativeBoundary};
use crate::boundary_ext::{
    ExternalBoundaryShared, ExternalDomainBoundary, FabricPortBoundary, FabricRoute,
    IrqDomainBoundary, IrqDomainState, PcieFunctionBoundary, PcieFunctionRouting, RemapMsiSender,
    SecurityBoundary, TranslationDomainBoundary,
};
use crate::dma_port::{DmaPort, DmaPortRegistry};
use crate::realizer::DomainRuntime;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::dma_port::DmaPortLookup;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::function_reset::{FunctionResetLookup, FunctionResetSink};
use rhetsim_core::iommu::{
    DomainId, IommuPerms, IommuProgram, TranslationDomainLookup, TranslationState,
};
use rhetsim_core::irq::{IrqDomainLookup, IrqLine, MsiDesc, MsiSender, MSI_ADDR_BASE};
use rhetsim_core::qos::TimedQosAdapter;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::MemSecurity;
use rhetsim_core::service::{
    DmaPortService, SharedServices, TranslationDomainService, DMA_PORT_SERVICE_KEY,
    TRANSLATION_DOMAIN_SERVICE_KEY,
};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_external::{
    ExternalConnectConfig, ExternalHelloRequest, ExternalIrqDesc as WireIrqDesc, IrqKind,
    WindowDesc, WindowSide,
};
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::{Boundary, BoundaryId, BoundaryKind, BoundarySide, BoundarySideId, DmaRequester};
use rhetsim_manifest::expanded::{
    BoundaryDesc, BoundarySideDesc, DomainPlan, ExpandedManifest, ExternalDomainDesc,
    IommuPermsDesc,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Boundary runtimes plus the side views that must be installed while their
/// domains are realized.
#[derive(Default)]
pub(crate) struct BoundarySet {
    runtimes: Vec<Box<dyn Boundary>>,
    fabric_qos: BTreeMap<String, Arc<TimedQosAdapter>>,
    bindings: BTreeMap<DomainPath, Vec<BoundaryViewBinding>>,
    pcie_routing: BTreeMap<String, Arc<PcieFunctionRouting>>,
    dma_ports: Arc<DmaPortRegistry>,
    dma_targets: Vec<DmaPortTarget>,
    pcie_reset: Arc<PcieResetRegistry>,
    translation_domains: Arc<TranslationDomainRegistry>,
    irq_domains: Arc<IrqDomainRegistry>,
    pending_irq_routes: Vec<PendingIrqRoute>,
    external_shared: BTreeMap<String, Arc<ExternalBoundaryShared>>,
    pending_external_irqs: Vec<PendingExternalIrq>,
    external_bus_bindings: Vec<(String, DomainPath, String)>,
}

/// One `external.irqs` route waiting for its side-A sink unit.
struct PendingExternalIrq {
    boundary_id: String,
    domain: DomainPath,
    sink_id: UnitId,
    irq_id: String,
    line: u32,
}

/// Boundary-owned TranslationDomain programming handles keyed by boundary id.
#[derive(Default)]
pub(crate) struct TranslationDomainRegistry {
    domains: BTreeMap<String, Arc<TranslationState>>,
}

impl TranslationDomainLookup for TranslationDomainRegistry {
    fn translation_domain(&self, id: &str) -> Option<Arc<dyn IommuProgram>> {
        self.domains
            .get(id)
            .map(|state| Arc::clone(state) as Arc<dyn IommuProgram>)
    }

    fn has_translation_domains(&self) -> bool {
        !self.domains.is_empty()
    }
}

/// Boundary-owned IrqDomain MSI routing handles keyed by boundary id.
#[derive(Default)]
pub(crate) struct IrqDomainRegistry {
    domains: BTreeMap<String, Arc<IrqDomainState>>,
}

impl IrqDomainLookup for IrqDomainRegistry {
    fn msi_sender(&self, domain: &str, stream: u32) -> Option<Arc<dyn MsiSender>> {
        self.domains.get(domain).map(|state| {
            Arc::new(RemapMsiSender::new(Arc::clone(state), stream)) as Arc<dyn MsiSender>
        })
    }
}

/// One `route.irq_sink` waiting for its domain's sink unit to be realized.
struct PendingIrqRoute {
    boundary_id: String,
    domain: DomainPath,
    sink_id: UnitId,
    state: Arc<IrqDomainState>,
    stream: u32,
    vector: u32,
    intid: u32,
}

/// Where a DMA port's accesses must land.
struct DmaPortTarget {
    port: String,
    domain: DomainPath,
    bus: Option<String>,
}

/// Function-reset routing keyed by `pcie_function` boundary id.
#[derive(Default)]
struct PcieResetRegistry {
    routing: BTreeMap<String, Arc<PcieFunctionRouting>>,
}

impl FunctionResetLookup for PcieResetRegistry {
    fn function_reset(&self, boundary: &str) -> Option<Arc<dyn FunctionResetSink>> {
        self.routing
            .get(boundary)
            .map(|routing| Arc::clone(routing) as Arc<dyn FunctionResetSink>)
    }
}

fn perms(perms: IommuPermsDesc) -> IommuPerms {
    match perms {
        IommuPermsDesc::Rw => IommuPerms::rw(),
        IommuPermsDesc::Ro => IommuPerms::ro(),
        IommuPermsDesc::Wo => IommuPerms::wo(),
    }
}

/// One side view to register and map in its domain.
pub(crate) struct BoundaryViewBinding {
    /// Boundary id.
    pub(crate) boundary_id: String,
    /// Side id (A/B).
    pub(crate) side: BoundarySideId,
    /// Qualified view unit id.
    pub(crate) view_id: UnitId,
    /// Domain-local memory bus id.
    pub(crate) bus: String,
    /// Window base in the domain.
    pub(crate) window_base: u64,
    /// Window size in bytes.
    pub(crate) window_size: u64,
    /// IRQ line on this side's controller.
    pub(crate) irq: Option<u32>,
    /// Qualified IRQ sink unit id.
    pub(crate) irq_sink: Option<UnitId>,
    /// The view unit; taken once by the owning domain.
    pub(crate) unit: Option<Arc<Mutex<Box<dyn Unit>>>>,
}

impl BoundarySet {
    /// Build boundary runtimes and distribute side views to their domains.
    pub(crate) fn build(
        expanded: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        timeline: Option<TimelineHandle>,
    ) -> RhetResult<Self> {
        let mut set = Self::default();
        // Translation and IRQ domain state must exist before a PCIe function
        // or a DMA port references it, so build the shared state in a prepass
        // and let the runtime loop attach it.
        let mut translations: BTreeMap<String, Arc<TranslationState>> = BTreeMap::new();
        let mut irq_domains: BTreeMap<String, Arc<IrqDomainState>> = BTreeMap::new();
        let mut pending_irq_routes: Vec<PendingIrqRoute> = Vec::new();
        for desc in &expanded.boundaries {
            if desc.kind == BoundaryKind::ExternalDomain && !desc.owner.is_platform() {
                return Err(RhetError::InvalidConfig(format!(
                    "boundary '{}' is an external_domain and requires owner = 'platform'",
                    desc.id
                )));
            }
            match desc.kind {
                BoundaryKind::TranslationDomain => {
                    let state = Arc::new(TranslationState::new());
                    if let Some(translation) = &desc.translation {
                        for stream in &translation.streams {
                            state.attach(stream.id, DomainId(stream.id))?;
                        }
                        for mapping in &translation.mappings {
                            state.attach(mapping.stream, DomainId(mapping.stream))?;
                            state.map(
                                mapping.stream,
                                mapping.iova_start,
                                mapping.iova_end,
                                mapping.pa_start,
                                perms(mapping.perms),
                            )?;
                        }
                    }
                    translations.insert(desc.id.clone(), state);
                }
                BoundaryKind::IrqDomain => {
                    let (intid_base, vectors) = desc
                        .irq_domain
                        .as_ref()
                        .map(|irq| (irq.intid_base, irq.vectors))
                        .unwrap_or((0, 0));
                    let state = Arc::new(IrqDomainState::new(intid_base, vectors));
                    if let Some(irq) = &desc.irq_domain {
                        let owner_domain = desc.sides.first().map(|side| side.domain.as_str());
                        for route in &irq.routes {
                            state.program_static(
                                route.stream,
                                route.vector,
                                route.intid,
                                MsiDesc {
                                    addr: MSI_ADDR_BASE,
                                    data: route.intid,
                                    vector: route.vector,
                                },
                                None,
                            )?;
                            if let Some(sink) = &route.irq_sink {
                                let domain = owner_domain.ok_or_else(|| {
                                    RhetError::InvalidConfig(format!(
                                        "IRQ domain boundary '{}' has no side A domain for route sink '{}'",
                                        desc.id, sink
                                    ))
                                })?;
                                let plan = plans
                                    .iter()
                                    .find(|plan| plan.domain.id == domain)
                                    .ok_or_else(|| {
                                        RhetError::InvalidConfig(format!(
                                            "IRQ domain boundary '{}' route sink domain '{}' is unknown",
                                            desc.id, domain
                                        ))
                                    })?;
                                pending_irq_routes.push(PendingIrqRoute {
                                    boundary_id: desc.id.clone(),
                                    domain: plan.path.clone(),
                                    sink_id: plan.path.qualify(sink),
                                    state: Arc::clone(&state),
                                    stream: route.stream,
                                    vector: route.vector,
                                    intid: route.intid,
                                });
                            }
                        }
                    }
                    irq_domains.insert(desc.id.clone(), state);
                }
                _ => {}
            }
        }
        set.irq_domains = Arc::new(IrqDomainRegistry {
            domains: irq_domains,
        });
        set.pending_irq_routes = pending_irq_routes;
        validate_external_cross_window_aliases(&expanded.boundaries, plans)?;
        for desc in &expanded.boundaries {
            let [side_desc_a, side_desc_b] = desc.sides.as_slice() else {
                return Err(RhetError::InvalidConfig(format!(
                    "boundary '{}' must declare exactly two sides",
                    desc.id
                )));
            };
            match desc.kind {
                BoundaryKind::Channel if desc.declarative => {
                    // Declarative channel (EM-1 IPCM): the vendor data path
                    // stays in the machine; the boundary has no side views.
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    set.runtimes
                        .push(Box::new(DeclarativeBoundary::declarative_channel(
                            BoundaryId::new(desc.id.clone()),
                            [side_a, side_b],
                        )));
                }
                BoundaryKind::Channel => {
                    let (side_a, bus_a) =
                        resolve_side(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let (side_b, bus_b) =
                        resolve_side(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let ChannelBuild { boundary, views } = ChannelBoundary::build(
                        BoundaryId::new(desc.id.clone()),
                        [side_a.clone(), side_b.clone()],
                    )?;
                    let [view_a, view_b] = views;
                    set.runtimes.push(Box::new(boundary));
                    set.bindings
                        .entry(side_a.domain.clone())
                        .or_default()
                        .push(binding(desc.id.clone(), side_a, bus_a, view_a)?);
                    set.bindings
                        .entry(side_b.domain.clone())
                        .or_default()
                        .push(binding(desc.id.clone(), side_b, bus_b, view_b)?);
                }
                BoundaryKind::PcieFunction => {
                    // Adapter-first: config/BAR/MSI/DMA stay in the host
                    // device. The boundary routes function-level reset and
                    // optionally owns DMA ports.
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let stream = desc
                        .pcie
                        .as_ref()
                        .and_then(|pcie| pcie.stream_id)
                        .unwrap_or(0);
                    let translation = desc
                        .pcie
                        .as_ref()
                        .and_then(|pcie| pcie.translation.as_ref())
                        .and_then(|id| translations.get(id).cloned());
                    let irq = desc
                        .pcie
                        .as_ref()
                        .and_then(|pcie| pcie.irq_domain.as_ref())
                        .and_then(|id| set.irq_domains.domains.get(id).cloned());
                    let routing = Arc::new(PcieFunctionRouting::new(translation, irq, stream));
                    let mut boundary = PcieFunctionBoundary::new(
                        BoundaryId::new(desc.id.clone()),
                        [side_a, side_b],
                        Arc::clone(&routing),
                    );
                    if !desc.dma_ports.is_empty() {
                        boundary = boundary.with_dma_port();
                    }
                    set.pcie_routing.insert(desc.id.clone(), routing);
                    set.runtimes.push(Box::new(boundary));
                }
                BoundaryKind::FabricPort => {
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let routes = desc
                        .fabric
                        .as_ref()
                        .map(|fabric| {
                            fabric
                                .routes
                                .iter()
                                .map(|route| FabricRoute {
                                    side: route.side,
                                    base: route.base,
                                    size: route.size,
                                    target_base: route.target_base,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut boundary = FabricPortBoundary::new(
                        BoundaryId::new(desc.id.clone()),
                        [side_a, side_b],
                        routes,
                    );
                    if let Some(qos) = desc.fabric.as_ref().and_then(|fabric| fabric.qos.as_ref()) {
                        boundary = boundary.with_qos_class(qos.qos_profile(), qos.class.clone());
                        if let Some(adapter) = boundary.timed_qos() {
                            set.fabric_qos.insert(desc.id.clone(), Arc::clone(adapter));
                        }
                    }
                    set.runtimes.push(Box::new(boundary));
                }
                BoundaryKind::TranslationDomain => {
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let state = translations
                        .get(&desc.id)
                        .cloned()
                        .unwrap_or_else(|| Arc::new(TranslationState::new()));
                    set.runtimes
                        .push(Box::new(TranslationDomainBoundary::with_state(
                            BoundaryId::new(desc.id.clone()),
                            [side_a, side_b],
                            state,
                        )));
                }
                BoundaryKind::IrqDomain => {
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let (intid_base, vectors) = desc
                        .irq_domain
                        .as_ref()
                        .map(|irq| (irq.intid_base, irq.vectors))
                        .unwrap_or((0, 0));
                    let state = set
                        .irq_domains
                        .domains
                        .get(&desc.id)
                        .cloned()
                        .unwrap_or_else(|| Arc::new(IrqDomainState::new(intid_base, vectors)));
                    set.runtimes.push(Box::new(IrqDomainBoundary::with_state(
                        BoundaryId::new(desc.id.clone()),
                        [side_a, side_b],
                        state,
                    )));
                }
                BoundaryKind::SecurityDomain => {
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let worlds = desc
                        .security
                        .as_ref()
                        .map(|security| security.worlds)
                        .unwrap_or([MemSecurity::NonSecure; 2]);
                    set.runtimes.push(Box::new(SecurityBoundary::new(
                        BoundaryId::new(desc.id.clone()),
                        [side_a, side_b],
                        worlds,
                    )));
                }
                BoundaryKind::ExternalDomain => {
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let side_a_plan = plans
                        .iter()
                        .find(|plan| plan.domain.id == side_desc_a.domain)
                        .ok_or_else(|| {
                            RhetError::InvalidConfig(format!(
                                "boundary '{}': unknown side A domain '{}'",
                                desc.id, side_desc_a.domain
                            ))
                        })?;
                    let bus_a =
                        resolve_mem_bus(desc, side_desc_a, &BoundarySideId::A, side_a_plan)?;
                    let fallback;
                    let external = match &desc.external {
                        Some(external) => external,
                        None => {
                            fallback = ExternalDomainDesc {
                                adapter: "test_double".into(),
                                protocol_version: 1,
                                ..ExternalDomainDesc::default()
                            };
                            &fallback
                        }
                    };
                    let timeout_ms = external.timeout_ms.unwrap_or(5000).max(1);
                    let connect = ExternalConnectConfig {
                        adapter: external.adapter.clone(),
                        endpoint: external.endpoint.clone(),
                        command: external.command.clone(),
                        timeout: Duration::from_millis(timeout_ms),
                        test_double: Default::default(),
                    };
                    let windows: Vec<WindowDesc> = external
                        .windows
                        .iter()
                        .enumerate()
                        .map(|(index, window)| WindowDesc {
                            id: index as u32,
                            side: match window.side {
                                BoundarySideId::A => WindowSide::A,
                                BoundarySideId::B => WindowSide::B,
                            },
                            base: window.base,
                            size: window.size,
                            target_base: window.target_base,
                        })
                        .collect();
                    let irqs = external
                        .irqs
                        .iter()
                        .map(|irq| WireIrqDesc {
                            id: irq.id.clone(),
                            line: irq.line,
                            kind: match irq.kind.as_str() {
                                "edge" => IrqKind::Edge,
                                _ => IrqKind::Level,
                            },
                        })
                        .collect();
                    let hello = ExternalHelloRequest {
                        op: "hello".into(),
                        time_ns: 0,
                        protocol_version: external.protocol_version,
                        boundary_id: desc.id.clone(),
                        adapter: external.adapter.clone(),
                        capabilities: desc
                            .capabilities()
                            .names()
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                        windows,
                        irqs,
                        epoch: 0,
                        event_results: Vec::new(),
                    };
                    let mut view_specs = Vec::new();
                    for (index, window) in external.windows.iter().enumerate() {
                        if window.side == BoundarySideId::A {
                            let view_id = side_a_plan.path.qualify(&desc.window_view_id(index));
                            view_specs.push((view_id, index as u32));
                        }
                    }
                    let build = ExternalDomainBoundary::build(
                        BoundaryId::new(desc.id.clone()),
                        [side_a.clone(), side_b.clone()],
                        desc.capabilities(),
                        connect,
                        hello,
                        view_specs,
                        timeline.clone(),
                    )?;
                    for view in build.window_views {
                        let window_id = view.window_id();
                        let window = external.windows.get(window_id as usize).ok_or_else(|| {
                            RhetError::RealizeFailed(format!(
                                "boundary '{}': window view {window_id} has no manifest window",
                                desc.id
                            ))
                        })?;
                        let view_id = view.id().clone();
                        set.bindings.entry(side_a.domain.clone()).or_default().push(
                            BoundaryViewBinding {
                                boundary_id: desc.id.clone(),
                                side: BoundarySideId::A,
                                view_id,
                                bus: bus_a.clone(),
                                window_base: window.base,
                                window_size: window.size,
                                irq: None,
                                irq_sink: None,
                                unit: Some(Arc::new(Mutex::new(Box::new(view) as Box<dyn Unit>))),
                            },
                        );
                    }
                    for irq in &external.irqs {
                        let sink_id = side_a_plan.path.qualify(&irq.sink);
                        set.pending_external_irqs.push(PendingExternalIrq {
                            boundary_id: desc.id.clone(),
                            domain: side_a_plan.path.clone(),
                            sink_id,
                            irq_id: irq.id.clone(),
                            line: irq.line,
                        });
                    }
                    set.external_shared
                        .insert(desc.id.clone(), Arc::clone(&build.shared));
                    set.external_bus_bindings.push((
                        desc.id.clone(),
                        side_a_plan.path.clone(),
                        bus_a,
                    ));
                    set.runtimes.push(Box::new(build.boundary));
                }
                BoundaryKind::Cxl | BoundaryKind::Chiplet => {
                    let side_a =
                        resolve_side_without_bus(desc, side_desc_a, BoundarySideId::A, plans)?;
                    let side_b =
                        resolve_side_without_bus(desc, side_desc_b, BoundarySideId::B, plans)?;
                    let boundary = DeclarativeBoundary::new(
                        desc.kind,
                        BoundaryId::new(desc.id.clone()),
                        [side_a, side_b],
                    )
                    .with_capabilities(desc.capabilities());
                    set.runtimes.push(Box::new(boundary));
                }
            }
        }

        set.translation_domains = Arc::new(TranslationDomainRegistry {
            domains: translations.clone(),
        });

        // 2. Boundary-owned DMA ports. Translation states are complete now,
        // so ports may reference any TranslationDomain declared on any
        // boundary. Target buses are bound after the domains are realized.
        let mut dma_ports = DmaPortRegistry::new();
        for desc in &expanded.boundaries {
            for port in &desc.dma_ports {
                let requester_side = port.requester_side.index();
                let target_side = port.target_side.index();
                let requester_plan = plan_for(plans, &desc.sides[requester_side].domain)
                    .ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "DMA port '{}': unknown requester domain '{}'",
                            port.id, desc.sides[requester_side].domain
                        ))
                    })?;
                let target_plan =
                    plan_for(plans, &desc.sides[target_side].domain).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "DMA port '{}': unknown target domain '{}'",
                            port.id, desc.sides[target_side].domain
                        ))
                    })?;
                let translation = match &port.translation {
                    Some(id) => Some(translations.get(id).cloned().ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "DMA port '{}': unknown translation domain '{id}'",
                            port.id
                        ))
                    })?),
                    None if port.identity => None,
                    None => {
                        return Err(RhetError::InvalidConfig(format!(
                            "DMA port '{}': set `identity` or reference a translation domain",
                            port.id
                        )))
                    }
                };
                let requester = DmaRequester {
                    side: port.requester_side,
                    domain: requester_plan.path.clone(),
                    unit: desc
                        .side_view_id(&desc.sides[requester_side])
                        .map(|view| requester_plan.path.qualify(&view)),
                    stream: port.stream_id,
                };
                let mut dma_port = DmaPort::new(port.id.clone(), requester, translation)
                    .with_qos_priority(port.priority.unwrap_or(0));
                if let Some(adapter) = set.fabric_qos.get(&desc.id) {
                    dma_port = dma_port.with_qos(Arc::clone(adapter));
                }
                dma_ports.insert(Arc::new(dma_port));
                set.dma_targets.push(DmaPortTarget {
                    port: port.id.clone(),
                    domain: target_plan.path.clone(),
                    bus: port.target_bus.clone(),
                });
            }
        }
        set.dma_ports = Arc::new(dma_ports);
        set.pcie_reset = Arc::new(PcieResetRegistry {
            routing: set.pcie_routing.clone(),
        });
        Ok(set)
    }

    /// Registry handed to `RealizeCtx` and exposed on the platform.
    pub(crate) fn dma_registry(&self) -> Arc<DmaPortRegistry> {
        Arc::clone(&self.dma_ports)
    }

    /// Programming registry handed to `RealizeCtx`.
    pub(crate) fn translation_registry(&self) -> Arc<dyn TranslationDomainLookup> {
        Arc::clone(&self.translation_domains) as Arc<dyn TranslationDomainLookup>
    }

    /// MSI routing registry handed to `RealizeCtx`.
    pub(crate) fn irq_domain_registry(&self) -> Arc<dyn IrqDomainLookup> {
        Arc::clone(&self.irq_domains) as Arc<dyn IrqDomainLookup>
    }

    /// Resolve IrqDomain route sinks to realized unit sinks in `domain`.
    pub(crate) fn bind_irq_domain_routes(
        &mut self,
        domain: &DomainPath,
        units: &UnitRegistry,
    ) -> RhetResult<()> {
        let mut remaining = Vec::with_capacity(self.pending_irq_routes.len());
        for route in std::mem::take(&mut self.pending_irq_routes) {
            if &route.domain != domain {
                remaining.push(route);
                continue;
            }
            let sink = units
                .get(&route.sink_id)
                .and_then(|unit| {
                    unit.lock_or_recover()
                        .capability_owned::<rhetsim_kit::unit::IrqSinkCapability>()
                })
                .ok_or_else(|| {
                    RhetError::RealizeFailed(format!(
                        "IRQ domain boundary '{}': route sink '{}' is not an IrqSink",
                        route.boundary_id, route.sink_id
                    ))
                })?;
            route
                .state
                .bind_line(route.stream, route.vector, IrqLine::new(sink, route.intid))?;
        }
        self.pending_irq_routes = remaining;
        Ok(())
    }

    /// Publish boundary registries into the realization-wide service table.
    pub(crate) fn publish_services(&self, services: &SharedServices) -> RhetResult<()> {
        let dma: Arc<dyn DmaPortLookup> = Arc::clone(&self.dma_ports) as Arc<dyn DmaPortLookup>;
        let translation: Arc<dyn TranslationDomainLookup> =
            Arc::clone(&self.translation_domains) as Arc<dyn TranslationDomainLookup>;
        services.replace(
            DMA_PORT_SERVICE_KEY,
            Arc::new(DmaPortService(dma)) as Arc<dyn std::any::Any + Send + Sync>,
        )?;
        services.replace(
            TRANSLATION_DOMAIN_SERVICE_KEY,
            Arc::new(TranslationDomainService(translation)) as Arc<dyn std::any::Any + Send + Sync>,
        )?;
        Ok(())
    }

    /// Function-reset routing handed to component factories.
    pub(crate) fn function_reset_registry(&self) -> Arc<dyn FunctionResetLookup> {
        Arc::clone(&self.pcie_reset) as Arc<dyn FunctionResetLookup>
    }

    /// Bind every port to its target domain's memory bus.
    ///
    /// Domains that were reserved for an adapter (or not realized yet, such
    /// as the root in the child-domain boot path) leave the port unbound and
    /// not-ready; a warning records the reason.
    pub(crate) fn bind_dma_buses(
        &self,
        domains: &[DomainRuntime],
        initiator_id: &dyn Fn(&str) -> Option<u32>,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        for target in &self.dma_targets {
            let Some(port) = self.dma_ports.get(&target.port) else {
                continue;
            };
            if let Some(unit) = port.requester().unit.as_ref() {
                if let Some(id) = initiator_id(unit.as_str()) {
                    port.set_visibility_initiator(id);
                }
            }
            let Some(runtime) = domains.iter().find(|runtime| runtime.path == target.domain) else {
                warnings.push(format!(
                    "DMA port '{}': target domain '{}' was not realized; port stays not-ready",
                    target.port,
                    target.domain.as_str()
                ));
                continue;
            };
            let bus = match target.bus.as_deref() {
                Some(id) => runtime.buses.mem_buses.get(id).cloned(),
                None if runtime.buses.mem_buses.len() == 1 => {
                    runtime.buses.mem_buses.values().next().cloned()
                }
                None => None,
            };
            if let Some(bus) = bus {
                port.attach_target(bus);
                continue;
            }
            if target.bus.is_none()
                && runtime.buses.mem_buses.is_empty()
                && runtime.host_memory.len() == 1
            {
                let memory = runtime
                    .host_memory
                    .values()
                    .next()
                    .expect("host memory len checked");
                port.attach_host_memory(Arc::clone(memory));
                continue;
            }
            warnings.push(format!(
                "DMA port '{}': target domain '{}' has no unique memory bus or host memory; port stays not-ready",
                target.port,
                target.domain.as_str()
            ));
        }
        warnings
    }

    /// Function-reset routing state for a PCIe boundary.
    #[allow(dead_code)] // Used by the DC-1 FLR bridge (A5.3).
    pub(crate) fn pcie_routing(&self, id: &str) -> Option<&Arc<PcieFunctionRouting>> {
        self.pcie_routing.get(id)
    }

    /// Take the side views belonging to one domain.
    pub(crate) fn take_bindings(&mut self, path: &DomainPath) -> Vec<BoundaryViewBinding> {
        self.bindings.remove(path).unwrap_or_default()
    }

    /// Resolve external-domain IRQ sink lines in one realized domain.
    pub(crate) fn bind_external_irqs(
        &mut self,
        path: &DomainPath,
        unit_reg: &UnitRegistry,
    ) -> RhetResult<()> {
        let mut by_boundary: BTreeMap<String, Vec<(String, IrqLine)>> = BTreeMap::new();
        for pending in self
            .pending_external_irqs
            .iter()
            .filter(|pending| &pending.domain == path)
        {
            let sink = unit_reg.get(&pending.sink_id).and_then(|unit| {
                unit.lock_or_recover()
                    .capability_owned::<rhetsim_kit::unit::IrqSinkCapability>()
            });
            let Some(sink) = sink else {
                return Err(RhetError::RealizeFailed(format!(
                    "boundary '{}': external irq '{}' sink '{}' is not an IrqSink",
                    pending.boundary_id, pending.irq_id, pending.sink_id
                )));
            };
            by_boundary
                .entry(pending.boundary_id.clone())
                .or_default()
                .push((pending.irq_id.clone(), IrqLine::new(sink, pending.line)));
        }
        for (boundary_id, lines) in by_boundary {
            let shared = self.external_shared.get(&boundary_id).ok_or_else(|| {
                RhetError::RealizeFailed(format!(
                    "boundary '{}': external shared state is missing",
                    boundary_id
                ))
            })?;
            shared.bind_irq_lines(lines)?;
        }
        Ok(())
    }

    /// Attach side-A memory buses to external boundaries realized in `path`.
    pub(crate) fn attach_external_buses_for_domain(
        &mut self,
        path: &DomainPath,
        buses: &std::collections::BTreeMap<String, Arc<MemBus>>,
    ) -> RhetResult<()> {
        let bindings: Vec<(String, String)> = self
            .external_bus_bindings
            .iter()
            .filter(|(_, domain, _)| domain == path)
            .map(|(boundary_id, _, bus)| (boundary_id.clone(), bus.clone()))
            .collect();
        for (boundary_id, bus_id) in bindings {
            let bus = buses.get(&bus_id).cloned().ok_or_else(|| {
                RhetError::RealizeFailed(format!(
                    "boundary '{}': side A memory bus '{}' was not realized",
                    boundary_id, bus_id
                ))
            })?;
            let shared = self.external_shared.get(&boundary_id).ok_or_else(|| {
                RhetError::RealizeFailed(format!(
                    "boundary '{}': external shared state is missing",
                    boundary_id
                ))
            })?;
            shared.attach_mem_bus(BoundarySideId::A, bus)?;
        }
        Ok(())
    }

    /// Arm every boundary after all domains have been realized.
    pub(crate) fn arm(&mut self) -> RhetResult<()> {
        for boundary in &mut self.runtimes {
            boundary.arm()?;
        }
        Ok(())
    }

    /// Transfer ownership of the runtime boundaries to the platform.
    pub(crate) fn into_boundaries(self) -> Vec<Box<dyn Boundary>> {
        self.runtimes
    }
}

fn binding(
    boundary_id: String,
    side: BoundarySide,
    bus: String,
    unit: Box<dyn Unit>,
) -> RhetResult<BoundaryViewBinding> {
    let view_id = side.view.clone().ok_or_else(|| {
        RhetError::RealizeFailed(format!(
            "boundary '{}' side {} has no view id",
            boundary_id,
            side.id.name()
        ))
    })?;
    Ok(BoundaryViewBinding {
        boundary_id,
        side: side.id,
        view_id,
        bus,
        window_base: side.window_base,
        window_size: side.window_size,
        irq: side.irq,
        irq_sink: side.irq_sink,
        unit: Some(Arc::new(Mutex::new(unit))),
    })
}

fn plan_for<'p, 'm>(plans: &'p [DomainPlan<'m>], domain: &str) -> Option<&'p DomainPlan<'m>> {
    plans.iter().find(|plan| plan.domain.id == domain)
}

fn resolve_side(
    boundary: &BoundaryDesc,
    side: &BoundarySideDesc,
    side_id: BoundarySideId,
    plans: &[DomainPlan<'_>],
) -> RhetResult<(BoundarySide, String)> {
    let plan = plans
        .iter()
        .find(|plan| plan.domain.id == side.domain)
        .ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "boundary '{}' side {}: unknown domain '{}'",
                boundary.id,
                side_id.name(),
                side.domain
            ))
        })?;
    let view = boundary
        .side_view_id(side)
        .map(|view| plan.path.qualify(&view));
    let bus = resolve_mem_bus(boundary, side, &side_id, plan)?;
    let irq_sink = side.irq_sink.as_deref().map(|sink| plan.path.qualify(sink));
    let runtime = BoundarySide {
        id: side_id,
        domain: plan.path.clone(),
        view,
        window_base: side.window_base,
        window_size: side.window_size,
        irq: side.irq,
        irq_sink,
    };
    Ok((runtime, bus))
}

fn resolve_side_without_bus(
    boundary: &BoundaryDesc,
    side: &BoundarySideDesc,
    side_id: BoundarySideId,
    plans: &[DomainPlan<'_>],
) -> RhetResult<BoundarySide> {
    let plan = plans
        .iter()
        .find(|plan| plan.domain.id == side.domain)
        .ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "boundary '{}' side {}: unknown domain '{}'",
                boundary.id,
                side_id.name(),
                side.domain
            ))
        })?;
    Ok(BoundarySide {
        id: side_id,
        domain: plan.path.clone(),
        view: boundary
            .side_view_id(side)
            .map(|view| plan.path.qualify(&view)),
        window_base: side.window_base,
        window_size: side.window_size,
        irq: side.irq,
        irq_sink: side.irq_sink.as_deref().map(|sink| plan.path.qualify(sink)),
    })
}

fn validate_external_cross_window_aliases(
    boundaries: &[BoundaryDesc],
    plans: &[DomainPlan<'_>],
) -> RhetResult<()> {
    let mut side_a_windows: Vec<(&str, usize, String, String, u64, u64)> = Vec::new();
    let mut side_b_targets: Vec<(&str, usize, String, String, u64, u64)> = Vec::new();
    for boundary in boundaries {
        if boundary.kind != BoundaryKind::ExternalDomain {
            continue;
        }
        let Some(external) = &boundary.external else {
            continue;
        };
        let [side_a_desc, _] = boundary.sides.as_slice() else {
            continue;
        };
        let Some(side_a_plan) = plan_for(plans, &side_a_desc.domain) else {
            continue;
        };
        let bus = resolve_mem_bus(boundary, side_a_desc, &BoundarySideId::A, side_a_plan)?;
        let domain = side_a_plan.path.as_str().to_string();
        for (index, window) in external.windows.iter().enumerate() {
            let (start, end) = match window.side {
                BoundarySideId::A => (window.base, window.base.checked_add(window.size)),
                BoundarySideId::B => (
                    window.target_base,
                    window.target_base.checked_add(window.size),
                ),
            };
            let Some(end) = end else {
                continue;
            };
            let entry = (
                boundary.id.as_str(),
                index,
                domain.clone(),
                bus.clone(),
                start,
                end,
            );
            match window.side {
                BoundarySideId::A => side_a_windows.push(entry),
                BoundarySideId::B => side_b_targets.push(entry),
            }
        }
    }
    for target in &side_b_targets {
        for window in &side_a_windows {
            if target.0 == window.0 || target.2 != window.2 || target.3 != window.3 {
                continue;
            }
            if target.4 < window.5 && window.4 < target.5 {
                return Err(RhetError::InvalidConfig(format!(
                    "boundary '{}' side-b window {} target [0x{:x}..0x{:x}) overlaps boundary '{}' side-a window {} [0x{:x}..0x{:x}) in domain '{}' bus '{}' (cross-boundary alias)",
                    target.0, target.1, target.4, target.5,
                    window.0, window.1, window.4, window.5,
                    target.2, target.3
                )));
            }
        }
    }
    Ok(())
}

fn resolve_mem_bus(
    boundary: &BoundaryDesc,
    side: &BoundarySideDesc,
    side_id: &BoundarySideId,
    plan: &DomainPlan<'_>,
) -> RhetResult<String> {
    let mem_buses: Vec<&str> = plan
        .domain
        .buses
        .iter()
        .filter_map(|bus| match bus {
            rhetsim_manifest::manifest::BusDesc::Mem { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    match side.bus.as_deref() {
        Some(id) if mem_buses.contains(&id) => Ok(id.to_string()),
        Some(id) => Err(RhetError::InvalidConfig(format!(
            "boundary '{}' side {}: bus '{}' is not a memory bus in domain '{}'",
            boundary.id,
            side_id.name(),
            id,
            plan.path.as_str()
        ))),
        None if mem_buses.len() == 1 => Ok(mem_buses[0].to_string()),
        None if mem_buses.is_empty() => Err(RhetError::InvalidConfig(format!(
            "boundary '{}' side {}: domain '{}' has no memory bus for the window",
            boundary.id,
            side_id.name(),
            plan.path.as_str()
        ))),
        None => Err(RhetError::InvalidConfig(format!(
            "boundary '{}' side {}: domain '{}' has multiple memory buses; set `bus`",
            boundary.id,
            side_id.name(),
            plan.path.as_str()
        ))),
    }
}
