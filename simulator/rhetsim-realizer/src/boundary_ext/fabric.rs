use super::*;

/// One Fabric/NoC window route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FabricRoute {
    /// Side that sees the window.
    pub side: BoundarySideId,
    /// Window base in that side's domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Target base in the peer domain.
    pub target_base: u64,
}

/// Fabric port: a window route table plus optional deterministic QoS
/// accounting test double.
pub struct FabricPortBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    routes: Vec<FabricRoute>,
    capabilities: BoundaryCapabilities,
    qos_class: Option<String>,
    qos: Option<Arc<dyn QosModel>>,
    timed_qos: Option<Arc<TimedQosAdapter>>,
}

impl FabricPortBoundary {
    /// Create a Fabric port with `routes`.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2], routes: Vec<FabricRoute>) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            routes,
            capabilities: BoundaryKind::FabricPort.capabilities(),
            qos_class: None,
            qos: None,
            timed_qos: None,
        }
    }

    /// Attach a deterministic QoS accounting model from `profile`, plus the
    /// runtime timed adapter that shapes boundary DMA traffic.
    pub fn with_qos(self, profile: QosProfile) -> Self {
        self.with_qos_class(profile, None)
    }

    /// Attach QoS plus the declarative traffic class label carried into the
    /// runtime adapter and completion evidence.
    pub fn with_qos_class(mut self, profile: QosProfile, class: Option<String>) -> Self {
        self.capabilities |= BoundaryCapabilities::QOS;
        let model: Arc<dyn QosModel> = Arc::new(DeterministicQos::new(profile));
        let mut adapter = TimedQosAdapter::from_shared(Arc::clone(&model));
        if let Some(class) = class.clone() {
            adapter = adapter.with_traffic_class(class);
        }
        self.qos_class = class;
        self.qos = Some(model);
        self.timed_qos = Some(Arc::new(adapter));
        self
    }

    /// Declarative traffic class label, when configured.
    pub fn qos_class(&self) -> Option<&str> {
        self.qos_class.as_deref()
    }

    /// Runtime timed adapter, when QoS is declared.
    pub fn timed_qos(&self) -> Option<&Arc<TimedQosAdapter>> {
        self.timed_qos.as_ref()
    }

    /// Attached QoS model, when declared.
    pub fn qos_model(&self) -> Option<&dyn QosModel> {
        self.qos.as_deref()
    }

    /// Plan deterministic request completions against the attached QoS model.
    pub fn plan_qos(&self, requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>> {
        match &self.qos {
            Some(qos) => qos.plan(requests),
            None => Err(RhetError::NotSupported("fabric QoS is not declared")),
        }
    }

    /// Route covering `addr` on `side`, if any.
    pub fn route_for(&self, side: BoundarySideId, addr: u64) -> Option<&FabricRoute> {
        self.routes.iter().find(|route| {
            route.side == side && addr >= route.base && addr < route.base.saturating_add(route.size)
        })
    }
}

impl Boundary for FabricPortBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::FabricPort
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.capabilities
    }

    fn sides(&self) -> &[BoundarySide; 2] {
        &self.sides
    }

    fn state(&self) -> BoundaryState {
        self.state
    }

    fn arm(&mut self) -> RhetResult<()> {
        arm_state(&mut self.state, &self.id)
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        quiesce_state(&mut self.state, &self.id)
    }

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn qos_ops(&self) -> Option<&dyn BoundaryQosOps> {
        self.capabilities
            .contains(BoundaryCapabilities::QOS)
            .then_some(self as &dyn BoundaryQosOps)
    }
}

impl BoundaryQosOps for FabricPortBoundary {
    fn qos_profile(&self) -> Option<QosProfile> {
        self.qos.as_ref().map(|qos| *qos.profile())
    }

    fn qos_class(&self) -> Option<&str> {
        self.qos_class.as_deref()
    }

    fn qos_plan(&self, requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>> {
        self.plan_qos(requests)
    }

    fn timed_qos(&self) -> Option<Arc<TimedQosAdapter>> {
        self.timed_qos.clone()
    }
}
