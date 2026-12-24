//! Cross-cutting boundary kinds (A5).
//!
//! These runtimes are deliberately small test doubles for the hardware models
//! that follow later: a Fabric port keeps a route table plus an optional
//! deterministic QoS accounting test double (latency/bandwidth/queue and
//! FIFO/strict-priority scheduling), a TranslationDomain wraps the core
//! `Iommu`, an IrqDomain wraps `IrqRemapTable`, a SecurityDomain checks side
//! worlds, and a PcieFunction routes function-level reset. None of them
//! models SMMU command queues, ITS/LPI/vGIC, a cycle-accurate NoC or
//! TrustZone world switching.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::iommu::{DeviceId, IrqRemapTable, TranslationState};
use rhetsim_core::irq::{IrqLine, MsiDesc, MsiSender};
use rhetsim_core::qos::{
    DeterministicQos, QosCompletion, QosModel, QosProfile, QosRequest, TimedQosAdapter,
};
use rhetsim_core::security::MemSecurity;
use rhetsim_core::sync::MutexExt;
use rhetsim_external::{
    connect_transport, ExternalClient, ExternalConnectConfig, ExternalHelloRequest,
};
use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundaryProbe, BoundarySide,
    BoundarySideId, BoundaryState, DomainPath, DomainPowerState,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

fn arm_state(state: &mut BoundaryState, id: &BoundaryId) -> RhetResult<()> {
    match state {
        BoundaryState::Created | BoundaryState::Quiesced => {
            *state = BoundaryState::Armed;
            Ok(())
        }
        BoundaryState::Armed => Err(RhetError::InvalidState(format!(
            "boundary '{}' is already armed",
            id
        ))),
    }
}

fn quiesce_state(state: &mut BoundaryState, id: &BoundaryId) -> RhetResult<()> {
    match state {
        BoundaryState::Armed => {
            *state = BoundaryState::Quiesced;
            Ok(())
        }
        _ => Err(RhetError::InvalidState(format!(
            "boundary '{}' is not armed",
            id
        ))),
    }
}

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

/// Translation domain boundary (SMMU/MPU test double).
pub struct TranslationDomainBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    translation: Arc<TranslationState>,
}

impl TranslationDomainBoundary {
    /// Create a translation boundary with default-deny state.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2]) -> Self {
        Self::with_state(id, sides, Arc::new(TranslationState::new()))
    }

    /// Create a translation boundary over shared state.
    pub fn with_state(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        translation: Arc<TranslationState>,
    ) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            translation,
        }
    }

    /// Shared translation state.
    pub fn translation(&self) -> &Arc<TranslationState> {
        &self.translation
    }
}

impl Boundary for TranslationDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::TranslationDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.kind().capabilities()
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
        self.translation.clear();
        Ok(())
    }
}

/// One interrupt-domain route.
#[derive(Clone)]
pub struct IrqRoute {
    /// Target INTID.
    pub intid: u32,
    /// Optional level line raised on delivery.
    pub line: Option<IrqLine>,
    /// Manifest-programmed route: preserved across guest function resets.
    pub static_route: bool,
}

/// IRQ remap state backed by `IrqRemapTable`.
pub struct IrqDomainState {
    remap: IrqRemapTable,
    intid_base: u32,
    vectors: u32,
    routes: Mutex<BTreeMap<(u32, u32), IrqRoute>>,
}

impl IrqDomainState {
    /// Create a domain covering `vectors` INTIDs from `intid_base`.
    pub fn new(intid_base: u32, vectors: u32) -> Self {
        Self {
            remap: IrqRemapTable::new(),
            intid_base,
            vectors,
            routes: Mutex::new(BTreeMap::new()),
        }
    }

    fn routes(&self) -> std::sync::MutexGuard<'_, BTreeMap<(u32, u32), IrqRoute>> {
        self.routes.lock_or_recover()
    }

    fn program_internal(
        &self,
        stream: u32,
        vector: u32,
        intid: u32,
        desc: MsiDesc,
        line: Option<IrqLine>,
        static_route: bool,
    ) -> RhetResult<()> {
        if vector >= self.vectors {
            return Err(RhetError::InvalidConfig(format!(
                "IRQ domain vector {vector} outside 0..{}",
                self.vectors
            )));
        }
        let end = self
            .intid_base
            .checked_add(self.vectors)
            .ok_or_else(|| RhetError::InvalidConfig("IRQ domain INTID range overflows".into()))?;
        if intid < self.intid_base || intid >= end {
            return Err(RhetError::InvalidConfig(format!(
                "INTID {intid} outside {:#x}..{end:#x}",
                self.intid_base
            )));
        }
        self.remap.program(DeviceId(stream), vector, desc)?;
        self.routes().insert(
            (stream, vector),
            IrqRoute {
                intid,
                line,
                static_route,
            },
        );
        Ok(())
    }

    /// Program `(stream, vector)` to `intid`, optionally raising `line`.
    ///
    /// This is the guest/runtime programming path: function-level reset
    /// removes the route together with its remap entry.
    pub fn program(
        &self,
        stream: u32,
        vector: u32,
        intid: u32,
        desc: MsiDesc,
        line: Option<IrqLine>,
    ) -> RhetResult<()> {
        self.program_internal(stream, vector, intid, desc, line, false)
    }

    /// Program a manifest-owned static route.
    ///
    /// Manifest routes (and their bound sink lines) survive function-level
    /// resets; only the guest-programmable remap entries are invalidated by
    /// [`Self::reset_stream`].
    pub fn program_static(
        &self,
        stream: u32,
        vector: u32,
        intid: u32,
        desc: MsiDesc,
        line: Option<IrqLine>,
    ) -> RhetResult<()> {
        self.program_internal(stream, vector, intid, desc, line, true)
    }

    /// Bind the `IrqSink` line for an already-programmed route.
    ///
    /// The manifest names a domain-local sink; the realizer resolves it once
    /// the sink unit exists and binds the line here. The line's IRQ number is
    /// the routed INTID.
    pub fn bind_line(&self, stream: u32, vector: u32, line: IrqLine) -> RhetResult<()> {
        let mut routes = self.routes();
        let route = routes.get_mut(&(stream, vector)).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "IRQ domain route stream {stream:#x} vector {vector} is not programmed"
            ))
        })?;
        route.line = Some(line);
        Ok(())
    }

    fn routed_intid(&self, stream: u32, vector: u32) -> RhetResult<u32> {
        let routes = self.routes();
        routes
            .get(&(stream, vector))
            .map(|route| route.intid)
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "stream {stream:#x} vector {vector} has no IRQ route"
                ))
            })
    }

    fn pulse_route(&self, stream: u32, vector: u32) -> RhetResult<u32> {
        let route = {
            let routes = self.routes();
            routes.get(&(stream, vector)).cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "stream {stream:#x} vector {vector} has no IRQ route"
                ))
            })?
        };
        let line = route.line.as_ref().ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "IRQ route stream {stream:#x} vector {vector} has no irq_sink target"
            ))
        })?;
        // An MSI write is a single edge-style pulse routed at the remapped
        // INTID; controllers latch it as pending and clear it on claim/complete.
        line.sink.pulse(route.intid)?;
        Ok(route.intid)
    }

    fn ensure_remapped(&self, stream: u32, vector: u32) -> RhetResult<()> {
        let is_static = {
            let routes = self.routes();
            routes
                .get(&(stream, vector))
                .is_some_and(|route| route.static_route)
        };
        if !is_static {
            let _ = self.remap.lookup(DeviceId(stream), vector)?;
        }
        Ok(())
    }

    /// Deliver `(stream, vector)`, returning the routed INTID.
    pub fn deliver(&self, stream: u32, vector: u32) -> RhetResult<u32> {
        self.ensure_remapped(stream, vector)?;
        self.pulse_route(stream, vector)
    }

    /// Deliver an MSI message through the explicit route.
    ///
    /// The route is selected by `(stream, desc.vector)`. The message address
    /// must lie in the platform MSI window and its data word must equal the
    /// routed INTID; then the target sink is pulsed at that INTID. Illegal or
    /// unwired routes return an error instead of being silently dropped.
    pub fn deliver_msi(&self, stream: u32, desc: &MsiDesc) -> RhetResult<u32> {
        desc.validate_message()?;
        self.ensure_remapped(stream, desc.vector)?;
        let intid = self.routed_intid(stream, desc.vector)?;
        if desc.data != intid {
            return Err(RhetError::InvalidConfig(format!(
                "MSI data {:#x} does not match routed INTID {intid} for stream {stream:#x} vector {}",
                desc.data, desc.vector
            )));
        }
        self.pulse_route(stream, desc.vector)
    }

    /// Invalidate one stream's guest-programmable state (FLR scope).
    ///
    /// Manifest-programmed static routes and their sink bindings are kept;
    /// guest-programmed routes/remaps for the stream are removed.
    pub fn reset_stream(&self, stream: u32) {
        self.remap.invalidate_device(DeviceId(stream));
        {
            let mut routes = self.routes.lock_or_recover();
            routes.retain(|(attached, _), route| *attached != stream || route.static_route);
        }
    }

    /// Clear all remap entries and routes.
    pub fn clear(&self) {
        self.remap.clear();
        {
            let mut routes = self.routes.lock_or_recover();
            routes.clear();
        }
    }
}

/// `MsiSender` backed by an [`IrqDomainState`].
pub struct RemapMsiSender {
    state: Arc<IrqDomainState>,
    stream: u32,
}

impl RemapMsiSender {
    /// Create a sender for `stream`.
    pub fn new(state: Arc<IrqDomainState>, stream: u32) -> Self {
        Self { state, stream }
    }
}

impl MsiSender for RemapMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
        self.state.deliver_msi(self.stream, desc).map(|_| ())
    }
}

/// IRQ-domain boundary (ITS/vGIC test double).
pub struct IrqDomainBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    irq: Arc<IrqDomainState>,
}

impl IrqDomainBoundary {
    /// Create an IRQ-domain boundary with `intid_base`/`vectors`.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2], intid_base: u32, vectors: u32) -> Self {
        Self::with_state(
            id,
            sides,
            Arc::new(IrqDomainState::new(intid_base, vectors)),
        )
    }

    /// Create an IRQ-domain boundary over shared state.
    pub fn with_state(id: BoundaryId, sides: [BoundarySide; 2], irq: Arc<IrqDomainState>) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            irq,
        }
    }

    /// Shared IRQ-domain state.
    pub fn irq(&self) -> &Arc<IrqDomainState> {
        &self.irq
    }
}

impl Boundary for IrqDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::IrqDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.kind().capabilities()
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
        self.irq.clear();
        Ok(())
    }
}

/// Security-domain boundary with one world per side.
pub struct SecurityBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    worlds: [MemSecurity; 2],
}

impl SecurityBoundary {
    /// Create a security boundary.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2], worlds: [MemSecurity; 2]) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            worlds,
        }
    }

    /// Whether `side` may access memory with the `required` attribute.
    ///
    /// Mirrors the MemBus world rule: NonSecure memory is open to every
    /// side, Secure memory needs the Secure side, Realm memory needs the
    /// Realm side. (Root exists only at the platform level and never
    /// crosses a boundary, so it has no counterpart here.)
    pub fn check(&self, side: BoundarySideId, required: MemSecurity) -> RhetResult<()> {
        let world = self.worlds[side.index()];
        let allowed = match required {
            MemSecurity::NonSecure => true,
            MemSecurity::Secure => world == MemSecurity::Secure,
            MemSecurity::Realm => world == MemSecurity::Realm,
        };
        if allowed {
            Ok(())
        } else {
            Err(RhetError::PermissionDenied(format!(
                "boundary '{}' side {} ({:?}) cannot access {:?} memory",
                self.id,
                side.name(),
                world,
                required
            )))
        }
    }
}

impl Boundary for SecurityBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::SecurityDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.kind().capabilities()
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

    fn security_world(&self, side: BoundarySideId) -> RhetResult<MemSecurity> {
        Ok(self.worlds[side.index()])
    }
}

impl SecurityBoundary {
    /// Domain that hosts `side`, for world derivation during realization.
    pub fn side_domain(&self, side: BoundarySideId) -> &DomainPath {
        &self.sides[side.index()].domain
    }

    /// Declared world of `side`.
    pub fn side_world(&self, side: BoundarySideId) -> MemSecurity {
        self.worlds[side.index()]
    }
}

pub use rhetsim_core::function_reset::FunctionResetSink;

/// Translation/IRQ state owned by one PCIe function.
pub struct PcieFunctionRouting {
    translation: Option<Arc<TranslationState>>,
    irq: Option<Arc<IrqDomainState>>,
    stream: u32,
    epoch: AtomicU64,
}

impl PcieFunctionRouting {
    /// Create routing state for `stream`.
    pub fn new(
        translation: Option<Arc<TranslationState>>,
        irq: Option<Arc<IrqDomainState>>,
        stream: u32,
    ) -> Self {
        Self {
            translation,
            irq,
            stream,
            epoch: AtomicU64::new(0),
        }
    }

    /// Number of function resets performed.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// `MsiSender` for this function's stream, when an IrqDomain is bound.
    pub fn msi_sender(&self) -> Option<Arc<dyn MsiSender>> {
        self.irq.as_ref().map(|irq| {
            Arc::new(RemapMsiSender::new(Arc::clone(irq), self.stream)) as Arc<dyn MsiSender>
        })
    }
}

impl FunctionResetSink for PcieFunctionRouting {
    fn reset_function(&self) -> RhetResult<()> {
        if let Some(translation) = &self.translation {
            translation.reset_stream(self.stream);
        }
        if let Some(irq) = &self.irq {
            irq.reset_stream(self.stream);
        }
        self.epoch.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

/// PCIe function boundary: function-level reset routing.
pub struct PcieFunctionBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    routing: Arc<PcieFunctionRouting>,
    power_states: [DomainPowerState; 2],
    capabilities: BoundaryCapabilities,
}

impl PcieFunctionBoundary {
    /// Create a PCIe-function boundary.
    pub fn new(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        routing: Arc<PcieFunctionRouting>,
    ) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            routing,
            power_states: [DomainPowerState::On; 2],
            capabilities: BoundaryKind::PcieFunction.capabilities(),
        }
    }

    /// Shared function routing state for the adapter device.
    pub fn routing(&self) -> &Arc<PcieFunctionRouting> {
        &self.routing
    }

    /// Add the DMA-port capability when the manifest declares a port.
    pub fn with_dma_port(mut self) -> Self {
        self.capabilities |= BoundaryCapabilities::DMA_PORT;
        self
    }
}

impl Boundary for PcieFunctionBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::PcieFunction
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
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        Ok(())
    }

    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        self.power_states[side.index()] = state;
        Ok(())
    }

    fn reset_function(&mut self, _side: BoundarySideId) -> RhetResult<()> {
        self.routing.reset_function()
    }
}

/// Runtime boundary for an external simulator domain.
///
/// `arm` establishes the configured transport (possibly spawning a child
/// process), performs the strict `hello` handshake and validates the
/// negotiated protocol; `quiesce`/`reset`/`shutdown` mirror the protocol
/// control requests. Window and IRQ data-plane forwarding lands in EXT-2.
pub struct ExternalDomainBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    power_states: [DomainPowerState; 2],
    capabilities: BoundaryCapabilities,
    connect: ExternalConnectConfig,
    hello: ExternalHelloRequest,
    client: Option<ExternalClient>,
    epoch: u32,
    fault: Option<String>,
}

impl ExternalDomainBoundary {
    /// Create an external-domain boundary with its connection config and the
    /// handshake template (`epoch` is filled per arm).
    pub fn new(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        capabilities: BoundaryCapabilities,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
    ) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            power_states: [DomainPowerState::On; 2],
            capabilities,
            connect,
            hello,
            client: None,
            epoch: 0,
            fault: None,
        }
    }

    /// Transport/adapter name (configured adapter before the first arm).
    pub fn transport_name(&self) -> &str {
        match &self.client {
            Some(client) => client.transport_name(),
            None => self.connect.adapter.as_str(),
        }
    }

    /// Completed `hello` handshake epoch (0 before the first handshake).
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Completed request/response roundtrips on the current connection.
    pub fn roundtrips(&self) -> u64 {
        self.client
            .as_ref()
            .map(ExternalClient::roundtrips)
            .unwrap_or(0)
    }

    fn ensure_healthy(&self) -> RhetResult<()> {
        if let Some(fault) = &self.fault {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is faulted: {fault}",
                self.id
            )));
        }
        Ok(())
    }

    /// Best-effort protocol shutdown and transport/process cleanup.
    pub fn shutdown(&mut self) -> RhetResult<()> {
        let result = match self.client.as_mut() {
            Some(client) => client.shutdown(),
            None => Ok(()),
        };
        self.client = None;
        self.fault = None;
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        result
    }
}

impl Boundary for ExternalDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::ExternalDomain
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
        self.ensure_healthy()?;
        if self.state == BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            )));
        }
        if self.client.is_none() {
            let transport = connect_transport(&self.connect)?;
            self.client = Some(ExternalClient::new(transport));
        }
        let mut hello = self.hello.clone();
        hello.epoch = self.epoch;
        hello.time_ns = 0;
        let result = match self.client.as_mut() {
            Some(client) => client.handshake(&hello),
            None => Err(RhetError::Internal(format!(
                "boundary '{}' lost its transport during arm",
                self.id
            ))),
        };
        match result {
            Ok(_) => {
                self.state = BoundaryState::Armed;
                Ok(())
            }
            Err(error) => {
                // Clean up the connection/child process and stay unarmed.
                self.client = None;
                Err(error)
            }
        }
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        self.ensure_healthy()?;
        if self.state != BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            )));
        }
        let result = match self.client.as_mut() {
            Some(client) => client.quiesce(),
            None => Err(RhetError::InvalidState(format!(
                "boundary '{}' has no armed transport",
                self.id
            ))),
        };
        match result {
            Ok(()) => {
                self.state = BoundaryState::Quiesced;
                Ok(())
            }
            Err(error) => {
                self.fault = Some(error.to_string());
                self.client = None;
                Err(error)
            }
        }
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.ensure_healthy()?;
        self.power_states = [DomainPowerState::On; 2];
        if self.client.is_none() {
            self.state = BoundaryState::Created;
            return Ok(());
        }
        let next_epoch = self
            .epoch
            .checked_add(1)
            .ok_or_else(|| RhetError::ProtocolError("external handshake epoch overflow".into()))?;
        let result = match self.client.as_mut() {
            Some(client) => client.reset(next_epoch),
            None => Ok(()),
        };
        self.state = BoundaryState::Created;
        match result {
            Ok(()) => {
                self.epoch = next_epoch;
                Ok(())
            }
            Err(error) => {
                self.fault = Some(error.to_string());
                self.client = None;
                Err(error)
            }
        }
    }

    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        self.power_states[side.index()] = state;
        Ok(())
    }

    fn probe(&self, _side: BoundarySideId, probe: &BoundaryProbe) -> RhetResult<u64> {
        match probe {
            BoundaryProbe::ExternalRoundTrips => Ok(self.roundtrips()),
            BoundaryProbe::DataRegister { .. } => Err(RhetError::NotSupported(
                "external_domain boundary has no shared data register",
            )),
        }
    }
}

impl Drop for ExternalDomainBoundary {
    fn drop(&mut self) {
        if let Some(mut client) = self.client.take() {
            let _ = client.shutdown();
        }
    }
}
