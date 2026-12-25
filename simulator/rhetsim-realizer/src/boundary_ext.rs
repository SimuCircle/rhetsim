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

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::checker::{Checker, Violation};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::iommu::{DeviceId, IrqRemapTable, TranslationState};
use rhetsim_core::irq::{IrqLine, MsiDesc, MsiSender};
use rhetsim_core::mem::{validate_access_size, AtomicOp, MemAccessKind, MemAccessSize, MemTarget};
use rhetsim_core::qos::{
    DeterministicQos, QosCompletion, QosModel, QosProfile, QosRequest, TimedQosAdapter,
};
use rhetsim_core::security::{MemSecurity, SecurityWorld};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{ClockDomain, TimelineHandle};
use rhetsim_core::unit::{RealizeCtx, Unit, UnitId};
use rhetsim_external::{
    connect_transport, decode_hex, encode_hex, event_result_wire_len, Event, EventResult,
    ExternalClient, ExternalConnectConfig, ExternalHelloRequest, ExternalHelloResponse, IrqKind,
    ResponseStatus, WindowDesc, WindowSide, EXTERNAL_MAX_MEM_BYTES, MAX_EVENT_RESULTS,
    MAX_EVENT_RESULTS_BYTES, MAX_EXTERNAL_WRITE_BYTES,
};
use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundaryProbe, BoundarySide,
    BoundarySideId, BoundaryState, BoundarySync, DomainPath, DomainPowerState,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const EXTERNAL_INITIATOR: u32 = 0;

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
/// The boundary owns the connection/client, negotiated windows/IRQs, pending
/// event results, IRQ latch state, local side A memory bus handle, checker and
/// metrics. Side-A window views and the boundary object share one
/// [`ExternalBoundaryShared`] state.
pub(crate) struct ExternalBoundaryShared {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    capabilities: BoundaryCapabilities,
    adapter: String,
    inner: Mutex<ExternalInner>,
}

/// Pieces produced when constructing an external-domain boundary.
pub struct ExternalDomainBuild {
    /// Boundary object owned by the platform.
    pub boundary: ExternalDomainBoundary,
    /// Side-A window views (runtime-only units mapped onto the side A bus).
    pub window_views: Vec<ExternalWindowView>,
    /// Shared state handle used by the realizer for IRQ/bus binding.
    pub(crate) shared: Arc<ExternalBoundaryShared>,
}

/// Runtime boundary handle for an external simulator domain.
pub struct ExternalDomainBoundary {
    shared: Arc<ExternalBoundaryShared>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalFaultKind {
    InvalidState,
    ProtocolError,
    Timeout,
}

impl ExternalFaultKind {
    fn name(self) -> &'static str {
        match self {
            Self::InvalidState => "invalid_state",
            Self::ProtocolError => "protocol_error",
            Self::Timeout => "timeout",
        }
    }

    fn canonical_detail(self) -> &'static str {
        match self {
            Self::InvalidState => "external boundary invalid state",
            Self::ProtocolError => "external protocol error",
            Self::Timeout => "external adapter timeout",
        }
    }
}

#[derive(Debug, Clone)]
struct ExternalFault {
    kind: ExternalFaultKind,
    message: String,
    canonical: String,
}

fn canonical_error_label(error: &RhetError) -> &'static str {
    match error {
        RhetError::Timeout(_) => "timeout",
        RhetError::ProtocolError(_) => "protocol_error",
        RhetError::Io(_) => "io_error",
        RhetError::InvalidState(_) => "invalid_state",
        RhetError::InvalidConfig(_) => "invalid_config",
        RhetError::RealizeFailed(_) => "realize_failed",
        RhetError::AddressNotMapped(_) => "address_not_mapped",
        RhetError::PermissionDenied(_) => "permission_denied",
        RhetError::TargetOff(_) => "target_off",
        RhetError::NotSupported(_) => "not_supported",
        _ => "error",
    }
}

#[derive(Clone)]
struct ExternalIrqState {
    id: String,
    line: u32,
    kind: IrqKind,
    irq_line: Option<IrqLine>,
    latched: bool,
}

#[derive(Debug, Default, Clone)]
struct ExternalMetrics {
    counters: BTreeMap<String, u64>,
}

impl ExternalMetrics {
    fn bump(&mut self, name: &str) {
        self.add(name, 1);
    }

    fn add(&mut self, name: &str, value: u64) {
        if value != 0 {
            *self.counters.entry(name.to_string()).or_default() += value;
        }
    }

    fn snapshot(&self) -> Vec<(String, u64)> {
        let mut out = self.counters.clone();
        for name in [
            "handshake_ok",
            "handshake_failed",
            "mem_read",
            "mem_write",
            "mem_atomic",
            "mem_read_bytes",
            "mem_write_bytes",
            "sync",
            "events_received",
            "events_applied",
            "events_dropped",
            "irq_raise",
            "irq_lower",
            "irq_pulse",
            "protocol_errors",
            "timeouts",
            "faults",
        ] {
            out.entry(name.to_string()).or_insert(0);
        }
        out.into_iter().collect()
    }
}

struct ExternalInner {
    id: BoundaryId,
    connect: ExternalConnectConfig,
    hello: ExternalHelloRequest,
    state: BoundaryState,
    power_states: [DomainPowerState; 2],
    client: Option<ExternalClient>,
    epoch: u32,
    fault: Option<ExternalFault>,
    time_ns: u64,
    last_sync: Option<(u32, u64)>,
    next_event_ns: Option<u64>,
    event_results: Vec<EventResult>,
    event_results_bytes: usize,
    next_write_id: u64,
    windows: Vec<WindowDesc>,
    irqs: Vec<ExternalIrqState>,
    local_bus: Option<Arc<MemBus>>,
    checker: Option<Arc<dyn Checker>>,
    timeline: Option<TimelineHandle>,
    metrics: ExternalMetrics,
    adapter_name: Option<String>,
    adapter_version: Option<String>,
    protocol_version: u32,
}

fn endpoint_scheme(endpoint: Option<&str>) -> &'static str {
    match endpoint.map(str::trim) {
        None => "inproc",
        Some("stdio") => "stdio",
        Some("inproc") => "inproc",
        Some(raw) if raw.starts_with("unix:") => "unix",
        Some(_) => "invalid",
    }
}

fn atomic_op_name(op: AtomicOp) -> &'static str {
    match op {
        AtomicOp::Swap => "swap",
        AtomicOp::Add => "add",
        AtomicOp::Xor => "xor",
        AtomicOp::And => "and",
        AtomicOp::Or => "or",
        AtomicOp::Min => "min",
        AtomicOp::Max => "max",
        AtomicOp::MinU => "minu",
        AtomicOp::MaxU => "maxu",
    }
}

fn atomic_width_mask(access_size: u32) -> u64 {
    let bits = access_size.saturating_mul(8);
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

fn atomic_op_from_name(name: &str) -> Option<AtomicOp> {
    match name {
        "swap" => Some(AtomicOp::Swap),
        "add" => Some(AtomicOp::Add),
        "xor" => Some(AtomicOp::Xor),
        "and" => Some(AtomicOp::And),
        "or" => Some(AtomicOp::Or),
        "min" => Some(AtomicOp::Min),
        "max" => Some(AtomicOp::Max),
        "minu" => Some(AtomicOp::MinU),
        "maxu" => Some(AtomicOp::MaxU),
        _ => None,
    }
}

fn mem_access_size_from_wire(size: u32) -> Option<MemAccessSize> {
    match size {
        1 => Some(MemAccessSize::U8),
        2 => Some(MemAccessSize::U16),
        4 => Some(MemAccessSize::U32),
        8 => Some(MemAccessSize::U64),
        _ => None,
    }
}

fn event_error_status(error: &RhetError) -> ResponseStatus {
    match error {
        RhetError::AddressNotMapped(_) => ResponseStatus::Unmapped,
        RhetError::PermissionDenied(_) => ResponseStatus::PermissionDenied,
        RhetError::TargetOff(_) => ResponseStatus::TargetOff,
        RhetError::InvalidState(_) => ResponseStatus::InvalidState,
        RhetError::NotSupported(_) => ResponseStatus::NotSupported,
        RhetError::ProtocolError(_) => ResponseStatus::ProtocolError,
        RhetError::Timeout(_) => ResponseStatus::InternalError,
        _ => ResponseStatus::InternalError,
    }
}

impl ExternalInner {
    fn new(
        id: BoundaryId,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
        timeline: Option<TimelineHandle>,
    ) -> Self {
        let windows = hello.windows.clone();
        let irqs = hello
            .irqs
            .iter()
            .map(|irq| ExternalIrqState {
                id: irq.id.clone(),
                line: irq.line,
                kind: irq.kind,
                irq_line: None,
                latched: false,
            })
            .collect();
        let protocol_version = hello.protocol_version;
        Self {
            id,
            connect,
            hello,
            state: BoundaryState::Created,
            power_states: [DomainPowerState::On; 2],
            client: None,
            epoch: 0,
            fault: None,
            time_ns: 0,
            last_sync: None,
            next_event_ns: None,
            event_results: Vec::new(),
            event_results_bytes: 0,
            next_write_id: 1,
            windows,
            irqs,
            local_bus: None,
            checker: None,
            timeline,
            metrics: ExternalMetrics::default(),
            adapter_name: None,
            adapter_version: None,
            protocol_version,
        }
    }

    fn timeline_event(&self, time_ns: u64, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            let mut timeline = timeline.lock_or_recover();
            timeline.record(time_ns, ClockDomain::Sim, kind, detail);
        }
    }

    fn timeline_observed(&self, time_ns: u64, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            let mut timeline = timeline.lock_or_recover();
            timeline.record_observed(time_ns, ClockDomain::Sim, kind, detail);
        }
    }

    fn checker_violation(&self, rule: &'static str, addr: u64, detail: String) {
        if let Some(checker) = &self.checker {
            checker.record(Violation {
                rule,
                addr,
                size: MemAccessSize::U8,
                kind: MemAccessKind::Read,
                initiator: 0,
                detail: detail.clone(),
            });
        }
        self.timeline_event(
            self.time_ns,
            "boundary.ext.checker",
            format!(
                "boundary={} epoch={} rule={rule} addr={addr:#x} detail={detail}",
                self.id, self.epoch
            ),
        );
    }

    fn fault_error(&self) -> Option<RhetError> {
        self.fault.as_ref().map(|fault| match fault.kind {
            ExternalFaultKind::Timeout => RhetError::Timeout(fault.message.clone()),
            ExternalFaultKind::ProtocolError => RhetError::ProtocolError(fault.message.clone()),
            ExternalFaultKind::InvalidState => RhetError::InvalidState(format!(
                "boundary '{}' faulted: {}",
                self.id, fault.message
            )),
        })
    }

    fn record_fault(&mut self, error: RhetError) -> RhetError {
        let (kind, message) = match &error {
            RhetError::Timeout(message) => {
                self.metrics.bump("timeouts");
                (ExternalFaultKind::Timeout, message.clone())
            }
            RhetError::ProtocolError(message) => {
                self.metrics.bump("protocol_errors");
                (ExternalFaultKind::ProtocolError, message.clone())
            }
            RhetError::Io(error) => {
                self.metrics.bump("protocol_errors");
                (
                    ExternalFaultKind::ProtocolError,
                    format!("external transport I/O error: {error}"),
                )
            }
            RhetError::InvalidState(message) => {
                self.metrics.bump("protocol_errors");
                (ExternalFaultKind::ProtocolError, message.clone())
            }
            other => {
                self.metrics.bump("protocol_errors");
                (ExternalFaultKind::InvalidState, other.to_string())
            }
        };
        self.metrics.bump("faults");
        let canonical = kind.canonical_detail().to_string();
        self.fault = Some(ExternalFault {
            kind,
            message: message.clone(),
            canonical: canonical.clone(),
        });
        self.client = None;
        self.clear_event_results();
        self.last_sync = None;
        self.next_event_ns = None;
        self.lower_level_irqs("fault");
        self.checker_violation(
            if kind == ExternalFaultKind::Timeout {
                "external_timeout"
            } else {
                "external_fault"
            },
            0,
            canonical.clone(),
        );
        self.timeline_event(
            self.time_ns,
            "boundary.ext.fault",
            format!(
                "boundary={} epoch={} fault_kind={} fault={canonical}",
                self.id,
                self.epoch,
                kind.name()
            ),
        );
        match kind {
            ExternalFaultKind::Timeout => RhetError::Timeout(message),
            ExternalFaultKind::ProtocolError => RhetError::ProtocolError(message),
            ExternalFaultKind::InvalidState => {
                RhetError::InvalidState(format!("boundary '{}' faulted: {message}", self.id))
            }
        }
    }

    fn lower_level_irqs(&mut self, reason: &str) {
        let mut lowered = Vec::new();
        for irq in &mut self.irqs {
            if irq.kind == IrqKind::Level && irq.latched {
                irq.latched = false;
                if let Some(line) = &irq.irq_line {
                    let _ = line.lower();
                }
                self.metrics.bump("irq_lower");
                lowered.push((irq.id.clone(), irq.line));
            }
        }
        for (irq_id, line) in lowered {
            self.timeline_event(
                self.time_ns,
                "boundary.ext.irq",
                format!(
                    "boundary={} epoch={} irq={irq_id} line={line} action=lower reason={reason}",
                    self.id, self.epoch
                ),
            );
        }
    }

    fn ensure_healthy(&self) -> RhetResult<()> {
        if let Some(error) = self.fault_error() {
            return Err(error);
        }
        Ok(())
    }

    fn side_power_off(&self) -> Option<DomainPowerState> {
        self.power_states
            .into_iter()
            .find(|state| *state != DomainPowerState::On)
    }

    fn ensure_armed(&self) -> RhetResult<()> {
        self.ensure_healthy()?;
        if self.state != BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            )));
        }
        if let Some(state) = self.side_power_off() {
            return Err(RhetError::TargetOff(format!(
                "boundary '{}' side a domain is {}",
                self.id,
                state.name()
            )));
        }
        Ok(())
    }

    fn clear_event_results(&mut self) {
        self.event_results.clear();
        self.event_results_bytes = 0;
    }

    fn take_event_results(&mut self) -> Vec<EventResult> {
        self.event_results_bytes = 0;
        std::mem::take(&mut self.event_results)
    }

    fn restore_event_results(&mut self, results: Vec<EventResult>) {
        for result in results {
            let _ = self.push_event_result(result);
        }
    }

    fn next_event_deadline(&self) -> Option<u64> {
        if self.state != BoundaryState::Armed || self.fault.is_some() {
            return None;
        }
        self.next_event_ns.filter(|next| *next > self.time_ns)
    }

    fn client_call<T>(
        &mut self,
        call: impl FnOnce(&mut ExternalClient) -> RhetResult<T>,
    ) -> RhetResult<T> {
        let result = self.client.as_mut().map(call);
        match result {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(self.record_fault(error)),
            None => Err(RhetError::InvalidState(format!(
                "boundary '{}' has no active transport",
                self.id
            ))),
        }
    }

    fn status_error(
        &mut self,
        status: ResponseStatus,
        detail: Option<String>,
        offset: u64,
    ) -> RhetError {
        let detail_or = |fallback: &str| {
            detail
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| fallback.to_string())
        };
        let error = match status {
            ResponseStatus::Ok => RhetError::Internal("external ok status mapped to error".into()),
            ResponseStatus::Unmapped => RhetError::AddressNotMapped(offset),
            ResponseStatus::PermissionDenied => {
                RhetError::PermissionDenied(detail_or("external adapter denied access"))
            }
            ResponseStatus::TargetOff => RhetError::TargetOff(detail_or("external target is off")),
            ResponseStatus::InvalidState => {
                RhetError::InvalidState(detail_or("external adapter invalid state"))
            }
            ResponseStatus::NotSupported => RhetError::NotSupported("external adapter operation"),
            ResponseStatus::ProtocolError => {
                RhetError::ProtocolError(detail_or("external adapter protocol error"))
            }
            ResponseStatus::InternalError => {
                RhetError::Internal(detail_or("external adapter internal error"))
            }
        };
        if status == ResponseStatus::ProtocolError {
            self.record_fault(error)
        } else {
            error
        }
    }

    fn arm(&mut self) -> RhetResult<()> {
        self.ensure_healthy()?;
        self.last_sync = None;
        if self.state == BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            )));
        }
        let rearm_from_quiesced = self.state == BoundaryState::Quiesced;
        if let Some(missing) = self.irqs.iter().find(|irq| irq.irq_line.is_none()) {
            return Err(RhetError::RealizeFailed(format!(
                "boundary '{}': external irq '{}' sink line is not bound",
                self.id, missing.id
            )));
        }
        if self.client.is_none() {
            match connect_transport(&self.connect) {
                Ok(transport) => self.client = Some(ExternalClient::new(transport)),
                Err(error) => {
                    self.metrics.bump("handshake_failed");
                    if matches!(error, RhetError::Timeout(_)) {
                        self.metrics.bump("timeouts");
                    }
                    self.timeline_event(
                        self.time_ns,
                        "boundary.ext.arm_failed",
                        format!(
                            "boundary={} epoch={} error={}",
                            self.id,
                            self.epoch,
                            canonical_error_label(&error)
                        ),
                    );
                    return Err(error);
                }
            }
        }
        if rearm_from_quiesced {
            self.epoch = match self.epoch.checked_add(1) {
                Some(epoch) => epoch,
                None => {
                    let error =
                        RhetError::ProtocolError("external handshake epoch overflow".into());
                    return Err(self.record_fault(error));
                }
            };
        }
        let mut hello = self.hello.clone();
        hello.epoch = self.epoch;
        hello.time_ns = self.time_ns;
        hello.event_results = self.take_event_results();
        let result = self
            .client
            .as_mut()
            .map(|client| client.handshake(&hello))
            .unwrap_or_else(|| {
                Err(RhetError::InvalidState(format!(
                    "boundary '{}' has no active transport",
                    self.id
                )))
            });
        match result {
            Ok(response) => {
                let ExternalHelloResponse {
                    events,
                    next_event_ns,
                    adapter_name,
                    adapter_version,
                    protocol_version,
                    ..
                } = response;
                self.adapter_name = adapter_name;
                self.adapter_version = adapter_version;
                self.protocol_version = protocol_version.unwrap_or(1);
                self.next_event_ns = next_event_ns;
                if let Err(error) = self.apply_events_or_fault(events) {
                    self.client = None;
                    self.state = BoundaryState::Created;
                    return Err(error);
                }
                self.metrics.bump("handshake_ok");
                self.state = BoundaryState::Armed;
                self.timeline_event(
                    self.time_ns,
                    "boundary.ext.arm",
                    format!(
                        "boundary={} epoch={} adapter={} name={} version={} protocol={} windows={} irqs={}",
                        self.id,
                        self.epoch,
                        self.connect.adapter,
                        self.adapter_name.as_deref().unwrap_or("-"),
                        self.adapter_version.as_deref().unwrap_or("-"),
                        self.protocol_version,
                        self.windows.len(),
                        self.irqs.len()
                    ),
                );
                Ok(())
            }
            Err(error) => {
                let pending = std::mem::take(&mut hello.event_results);
                self.restore_event_results(pending);
                self.metrics.bump("handshake_failed");
                if matches!(error, RhetError::Timeout(_)) {
                    self.metrics.bump("timeouts");
                }
                if matches!(error, RhetError::ProtocolError(_)) {
                    self.metrics.bump("protocol_errors");
                }
                self.client = None;
                self.state = BoundaryState::Created;
                self.timeline_event(
                    self.time_ns,
                    "boundary.ext.arm_failed",
                    format!(
                        "boundary={} epoch={} error={}",
                        self.id,
                        self.epoch,
                        canonical_error_label(&error)
                    ),
                );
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
        let time_ns = self.time_ns;
        let call = self.client.as_mut().map(ExternalClient::quiesce);
        let response = match call {
            Some(Ok(response)) => response,
            Some(Err(error)) => return Err(self.record_fault(error)),
            None => {
                return Err(RhetError::InvalidState(format!(
                    "boundary '{}' has no armed transport",
                    self.id
                )))
            }
        };
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = None;
        self.lower_level_irqs("quiesce");
        self.state = BoundaryState::Quiesced;
        self.metrics.bump("quiesce");
        self.timeline_event(
            time_ns,
            "boundary.ext.quiesce",
            format!("boundary={} epoch={}", self.id, self.epoch),
        );
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        if let Some(error) = self.fault_error() {
            return Err(error);
        }
        let time_ns = self.time_ns;
        if self.client.is_none() {
            self.clear_event_results();
            self.lower_level_irqs("reset");
            self.last_sync = None;
            self.next_event_ns = None;
            self.power_states = [DomainPowerState::On; 2];
            self.state = BoundaryState::Created;
            return Ok(());
        }
        let next_epoch = match self.epoch.checked_add(1) {
            Some(epoch) => epoch,
            None => {
                let error = RhetError::ProtocolError("external handshake epoch overflow".into());
                return Err(self.record_fault(error));
            }
        };
        // Reset clears pending results from the old epoch; events delivered in
        // the reset response are applied below and their new receipts remain
        // queued for the next request.
        self.clear_event_results();
        let call = self.client.as_mut().map(|client| client.reset(next_epoch));
        let response = match call {
            Some(Ok(response)) => response,
            Some(Err(error)) => {
                self.clear_event_results();
                self.lower_level_irqs("reset");
                self.last_sync = None;
                self.next_event_ns = None;
                self.power_states = [DomainPowerState::On; 2];
                self.state = BoundaryState::Created;
                return Err(self.record_fault(error));
            }
            None => {
                self.state = BoundaryState::Created;
                return Ok(());
            }
        };
        if let Err(error) = self.apply_events_or_fault(response.events) {
            self.state = BoundaryState::Created;
            return Err(error);
        }
        self.next_event_ns = None;
        self.lower_level_irqs("reset");
        self.last_sync = None;
        self.epoch = next_epoch;
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        self.metrics.bump("reset");
        self.timeline_event(
            time_ns,
            "boundary.ext.reset",
            format!("boundary={} epoch={next_epoch}", self.id),
        );
        Ok(())
    }

    fn shutdown(&mut self) -> RhetResult<()> {
        let time_ns = self.time_ns;
        let pending = if self.client.is_some() {
            self.take_event_results()
        } else {
            Vec::new()
        };
        let call = self
            .client
            .as_mut()
            .map(|client| client.shutdown_with_results(pending));
        let result = match call {
            Some(Ok(response)) => {
                let apply = self.apply_events(response.events);
                self.next_event_ns = response.next_event_ns;
                apply
            }
            Some(Err(error)) => Err(error),
            None => Ok(()),
        };
        self.lower_level_irqs("shutdown");
        self.client = None;
        self.clear_event_results();
        self.last_sync = None;
        self.next_event_ns = None;
        self.fault = None;
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        if result.is_ok() {
            self.metrics.bump("shutdown");
            self.timeline_event(
                time_ns,
                "boundary.ext.shutdown",
                format!("boundary={} epoch={}", self.id, self.epoch),
            );
        }
        result
    }

    fn sync_time(&mut self, time_ns: u64) -> RhetResult<()> {
        if let Some(error) = self.fault_error() {
            return Err(error);
        }
        if self.state != BoundaryState::Armed {
            return Ok(());
        }
        if self.last_sync == Some((self.epoch, time_ns)) {
            return Ok(());
        }
        if time_ns < self.time_ns {
            let error = RhetError::ProtocolError(format!(
                "boundary '{}' sync time {time_ns} went backwards from {}",
                self.id, self.time_ns
            ));
            return Err(self.record_fault(error));
        }
        let results = self.take_event_results();
        let call = self
            .client
            .as_mut()
            .map(|client| client.sync(time_ns, results));
        let response = match call {
            Some(Ok(response)) => response,
            Some(Err(error)) => return Err(self.record_fault(error)),
            None => {
                return Err(RhetError::InvalidState(format!(
                    "boundary '{}' has no active transport",
                    self.id
                )))
            }
        };
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.time_ns = time_ns;
        self.metrics.bump("sync");
        if response.status != ResponseStatus::Ok {
            return Err(self.status_error(response.status, response.detail, 0));
        }
        self.last_sync = Some((self.epoch, time_ns));
        Ok(())
    }

    fn apply_events_or_fault(&mut self, events: Vec<Event>) -> RhetResult<()> {
        match self.apply_events(events) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.record_fault(error)),
        }
    }

    fn apply_events(&mut self, events: Vec<Event>) -> RhetResult<()> {
        self.metrics.add("events_received", events.len() as u64);
        for event in events {
            self.apply_event(event)?;
        }
        Ok(())
    }

    fn push_event_result(&mut self, result: EventResult) -> RhetResult<()> {
        if self.event_results.len() >= MAX_EVENT_RESULTS {
            return Err(RhetError::ProtocolError(format!(
                "boundary '{}' event_results queue exceeds limit {MAX_EVENT_RESULTS}",
                self.id
            )));
        }
        let result_bytes = event_result_wire_len(&result)?;
        let total = self.event_results_bytes.checked_add(result_bytes).ok_or_else(|| {
            RhetError::ProtocolError(format!(
                "boundary '{}' event_results serialized size exceeds limit {MAX_EVENT_RESULTS_BYTES}",
                self.id
            ))
        })?;
        if total > MAX_EVENT_RESULTS_BYTES {
            return Err(RhetError::ProtocolError(format!(
                "boundary '{}' event_results serialized size {total} exceeds limit {MAX_EVENT_RESULTS_BYTES}",
                self.id
            )));
        }
        self.event_results_bytes = total;
        self.event_results.push(result);
        Ok(())
    }

    fn apply_event(&mut self, event: Event) -> RhetResult<()> {
        match event {
            Event::LocalMem {
                id: event_id,
                time_ns,
                seq: _,
                window,
                offset,
                op,
                len,
                data,
                access_size,
                atomic_op,
                src,
                expected,
                new_value,
            } => self.apply_local_mem_event(
                event_id,
                time_ns,
                window,
                offset,
                &op,
                len,
                data.as_deref(),
                access_size,
                atomic_op.as_deref(),
                src,
                expected,
                new_value,
            ),
            Event::Irq {
                id: event_id,
                time_ns,
                seq: _,
                irq_id,
                action,
            } => self.apply_irq_event(event_id, time_ns, &irq_id, &action),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_local_mem_event(
        &mut self,
        event_id: u64,
        time_ns: u64,
        window_id: u32,
        offset: u64,
        op: &str,
        len: u32,
        data: Option<&str>,
        access_size: Option<u32>,
        atomic_op: Option<&str>,
        src: Option<u64>,
        expected: Option<u64>,
        new_value: Option<u64>,
    ) -> RhetResult<()> {
        let Some(window) = self
            .windows
            .iter()
            .find(|candidate| candidate.id == window_id)
            .cloned()
        else {
            let message = format!(
                "boundary '{}': event {} references unknown window {window_id}",
                self.id, event_id
            );
            self.checker_violation("external_protocol", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        if window.side != WindowSide::B {
            let message = format!(
                "boundary '{}': event {} window {window_id} is not a side-b window",
                self.id, event_id
            );
            self.checker_violation("external_protocol", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        }
        if let Some(state) = self.side_power_off() {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_target_off",
                offset,
                format!(
                    "local_mem event {event_id} dropped: side a domain is {}",
                    state.name()
                ),
            );
            return self.push_event_result(EventResult {
                event_id,
                status: ResponseStatus::TargetOff,
                detail: Some("side a domain is not on".into()),
                data: None,
                old: None,
            });
        }
        let Some(bus) = self.local_bus.clone() else {
            let message = format!(
                "boundary '{}' has no side A memory bus for local_mem event {event_id}",
                self.id
            );
            self.checker_violation("external_protocol", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        let width = match op {
            "atomic" => u64::from(access_size.unwrap_or(0)),
            _ => u64::from(len),
        };
        let Some(end) = offset.checked_add(width) else {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_unmapped",
                offset,
                format!("local_mem event {event_id} range overflows"),
            );
            return self.push_event_result(EventResult {
                event_id,
                status: ResponseStatus::Unmapped,
                detail: Some("event range overflows".into()),
                data: None,
                old: None,
            });
        };
        if end > window.size {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_unmapped",
                offset,
                format!(
                    "local_mem event {event_id} offset {offset:#x} len {width} exceeds window size {:#x}",
                    window.size
                ),
            );
            return self.push_event_result(EventResult {
                event_id,
                status: ResponseStatus::Unmapped,
                detail: Some("event range is outside the side-b window".into()),
                data: None,
                old: None,
            });
        }
        let Some(local_addr) = window.target_base.checked_add(offset) else {
            let message = format!(
                "boundary '{}': side-b window {window_id} target overflows",
                self.id
            );
            self.checker_violation("external_unmapped", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        let result = match op {
            "read" => match bus.read_bytes(
                local_addr,
                len as usize,
                EXTERNAL_INITIATOR,
                SecurityWorld::Normal,
            ) {
                Ok(bytes) => EventResult {
                    event_id,
                    status: ResponseStatus::Ok,
                    detail: None,
                    data: Some(encode_hex(&bytes)),
                    old: None,
                },
                Err(error) => {
                    let status = event_error_status(&error);
                    self.metrics.bump("events_dropped");
                    self.checker_violation("external_local_mem", local_addr, error.to_string());
                    EventResult {
                        event_id,
                        status,
                        detail: Some(error.to_string()),
                        data: None,
                        old: None,
                    }
                }
            },
            "write" => {
                let bytes = decode_hex(data.unwrap_or(""))?;
                match bus.write_bytes(
                    local_addr,
                    &bytes,
                    EXTERNAL_INITIATOR,
                    SecurityWorld::Normal,
                ) {
                    Ok(()) => EventResult {
                        event_id,
                        status: ResponseStatus::Ok,
                        detail: None,
                        data: None,
                        old: None,
                    },
                    Err(error) => {
                        let status = event_error_status(&error);
                        self.metrics.bump("events_dropped");
                        self.checker_violation("external_local_mem", local_addr, error.to_string());
                        EventResult {
                            event_id,
                            status,
                            detail: Some(error.to_string()),
                            data: None,
                            old: None,
                        }
                    }
                }
            }
            "atomic" => {
                let Some(mem_size) = mem_access_size_from_wire(access_size.unwrap_or(0)) else {
                    let message = format!(
                        "boundary '{}': local_mem atomic event {event_id} has invalid access_size",
                        self.id
                    );
                    self.checker_violation("external_protocol", offset, message.clone());
                    return Err(RhetError::ProtocolError(message));
                };
                let access = if atomic_op == Some("cas") {
                    bus.atomic_cas(
                        local_addr,
                        mem_size,
                        expected.unwrap_or(0),
                        new_value.unwrap_or(0),
                        EXTERNAL_INITIATOR,
                        SecurityWorld::Normal,
                    )
                } else {
                    let Some(op) = atomic_op.and_then(atomic_op_from_name) else {
                        let message = format!(
                            "boundary '{}': local_mem atomic event {event_id} has invalid op",
                            self.id
                        );
                        self.checker_violation("external_protocol", offset, message.clone());
                        return Err(RhetError::ProtocolError(message));
                    };
                    bus.atomic_rmw(
                        local_addr,
                        mem_size,
                        op,
                        src.unwrap_or(0),
                        EXTERNAL_INITIATOR,
                        SecurityWorld::Normal,
                    )
                };
                match access {
                    Ok(old) => EventResult {
                        event_id,
                        status: ResponseStatus::Ok,
                        detail: None,
                        data: None,
                        old: Some(old & atomic_width_mask(access_size.unwrap_or(0))),
                    },
                    Err(error) => {
                        let status = event_error_status(&error);
                        self.metrics.bump("events_dropped");
                        self.checker_violation("external_local_mem", local_addr, error.to_string());
                        EventResult {
                            event_id,
                            status,
                            detail: Some(error.to_string()),
                            data: None,
                            old: None,
                        }
                    }
                }
            }
            other => {
                let message = format!(
                    "boundary '{}': local_mem event {event_id} has unsupported op '{other}'",
                    self.id
                );
                self.checker_violation("external_protocol", offset, message.clone());
                return Err(RhetError::ProtocolError(message));
            }
        };
        let applied = result.status == ResponseStatus::Ok;
        let result_status = result.status;
        self.push_event_result(result)?;
        if applied {
            self.metrics.bump("events_applied");
            self.timeline_event(
                time_ns,
                "boundary.ext.local_mem",
                format!(
                    "boundary={} epoch={} event_id={event_id} window={window_id} offset={offset:#x} op={op} len={len} status={}",
                    self.id,
                    self.epoch,
                    result_status.name()
                ),
            );
        }
        Ok(())
    }

    fn apply_irq_event(
        &mut self,
        event_id: u64,
        time_ns: u64,
        irq_id: &str,
        action: &str,
    ) -> RhetResult<()> {
        let Some(index) = self.irqs.iter().position(|irq| irq.id == irq_id) else {
            let message = format!(
                "boundary '{}': event {} references undeclared irq '{irq_id}'",
                self.id, event_id
            );
            self.checker_violation("external_protocol", 0, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        let kind = self.irqs[index].kind;
        let valid = match kind {
            IrqKind::Level => matches!(action, "raise" | "lower"),
            IrqKind::Edge => action == "pulse",
        };
        if !valid {
            let message = format!(
                "boundary '{}': event {} action '{action}' is invalid for {} irq '{irq_id}'",
                self.id,
                event_id,
                kind.name()
            );
            self.checker_violation("external_protocol", 0, message.clone());
            return Err(RhetError::ProtocolError(message));
        }
        if let Some(state) = self.side_power_off() {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_target_off",
                0,
                format!(
                    "irq event {event_id} dropped: side a domain is {}",
                    state.name()
                ),
            );
            return Ok(());
        }
        let line = self.irqs[index].irq_line.clone();
        let line = line.ok_or_else(|| {
            let message = format!(
                "boundary '{}': irq '{irq_id}' has no bound sink line",
                self.id
            );
            self.checker_violation("external_protocol", 0, message.clone());
            RhetError::ProtocolError(message)
        })?;
        let line_number = self.irqs[index].line;
        let mut changed = true;
        match action {
            "raise" => {
                self.metrics.bump("irq_raise");
                if self.irqs[index].latched {
                    changed = false;
                } else {
                    line.raise()?;
                    self.irqs[index].latched = true;
                }
            }
            "lower" => {
                self.metrics.bump("irq_lower");
                if !self.irqs[index].latched {
                    changed = false;
                } else {
                    line.lower()?;
                    self.irqs[index].latched = false;
                }
            }
            "pulse" => {
                self.metrics.bump("irq_pulse");
                line.pulse()?;
            }
            _ => unreachable!("action validated above"),
        }
        self.metrics.bump("events_applied");
        if changed {
            self.timeline_event(
                time_ns,
                "boundary.ext.irq",
                format!(
                    "boundary={} epoch={} event_id={event_id} irq={irq_id} line={line_number} action={action}",
                    self.id, self.epoch
                ),
            );
        }
        Ok(())
    }

    fn check_host_window(&self, window: u32, offset: u64, len: u64) -> RhetResult<()> {
        let Some(desc) = self
            .windows
            .iter()
            .find(|candidate| candidate.id == window && candidate.side == WindowSide::A)
        else {
            return Err(RhetError::InvalidConfig(format!(
                "boundary '{}': window {window} is not a side-a window",
                self.id
            )));
        };
        let end = offset
            .checked_add(len)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > desc.size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        Ok(())
    }

    fn host_mem_read(&mut self, window: u32, offset: u64, len: u32) -> RhetResult<Vec<u8>> {
        self.ensure_armed()?;
        self.check_host_window(window, offset, u64::from(len))?;
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let response =
            self.client_call(|client| client.mem_read(time_ns, window, offset, len, results))?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.metrics.bump("mem_read");
        self.metrics.bump(&format!("mem_read.window.{window}"));
        self.metrics
            .bump(&format!("mem_read.status.{}", status.name()));
        if status != ResponseStatus::Ok {
            return Err(self.status_error(status, detail, offset));
        }
        let data = decode_hex(response.data.as_deref().unwrap_or(""))?;
        if data.len() != len as usize {
            let error = RhetError::ProtocolError(format!(
                "mem_read response length {} does not match {len}",
                data.len()
            ));
            return Err(self.record_fault(error));
        }
        self.metrics.add("mem_read_bytes", u64::from(len));
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_read",
            format!(
                "boundary={} epoch={} window={window} offset={offset:#x} len={len}",
                self.id, self.epoch
            ),
        );
        Ok(data)
    }

    fn host_mem_write(&mut self, window: u32, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.ensure_armed()?;
        self.check_host_window(window, offset, data.len() as u64)?;
        if data.len() > EXTERNAL_MAX_MEM_BYTES {
            return Err(RhetError::InvalidConfig(format!(
                "mem_write len {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                data.len()
            )));
        }
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let response =
            self.client_call(|client| client.mem_write(time_ns, window, offset, data, results))?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.metrics.bump("mem_write");
        self.metrics.bump(&format!("mem_write.window.{window}"));
        self.metrics
            .bump(&format!("mem_write.status.{}", status.name()));
        if status != ResponseStatus::Ok {
            return Err(self.status_error(status, detail, offset));
        }
        self.metrics.add("mem_write_bytes", data.len() as u64);
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_write",
            format!(
                "boundary={} epoch={} window={window} offset={offset:#x} len={}",
                self.id,
                self.epoch,
                data.len()
            ),
        );
        Ok(())
    }

    fn host_bulk_write(&mut self, window: u32, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.host_bulk_write_chunks(window, &[(offset, data)])
    }

    fn host_bulk_write_chunks(&mut self, window: u32, chunks: &[(u64, &[u8])]) -> RhetResult<()> {
        let start = chunks.first().map(|(offset, _)| *offset).unwrap_or(0);
        let mut expected = start;
        let mut total_len = 0usize;
        for (offset, data) in chunks {
            if *offset != expected {
                return Err(RhetError::InvalidConfig(format!(
                    "external write chunks must be contiguous: expected offset {expected:#x}, got {offset:#x}"
                )));
            }
            expected = offset.checked_add(data.len() as u64).ok_or_else(|| {
                RhetError::InvalidConfig("external write chunk offset overflow".into())
            })?;
            total_len = total_len
                .checked_add(data.len())
                .ok_or_else(|| RhetError::InvalidConfig("external write length overflow".into()))?;
        }
        if total_len > MAX_EXTERNAL_WRITE_BYTES {
            return Err(RhetError::NotSupported(
                "external chunked write exceeds MAX_EXTERNAL_WRITE_BYTES",
            ));
        }
        self.ensure_armed()?;
        self.check_host_window(window, start, total_len as u64)?;
        if total_len == 0 {
            return Ok(());
        }
        if chunks.len() == 1 && total_len <= EXTERNAL_MAX_MEM_BYTES {
            return self.host_mem_write(window, start, chunks[0].1);
        }
        let time_ns = self.time_ns;
        let write_id = self.next_write_id;
        self.next_write_id = self.next_write_id.checked_add(1).ok_or_else(|| {
            let error = RhetError::ProtocolError("external write_id overflow".into());
            self.record_fault(error)
        })?;
        let results = self.take_event_results();
        let response = self.client_call(|client| {
            client.mem_write_begin(time_ns, window, start, total_len as u64, write_id, results)
        })?;
        let begin_status = response.status;
        let begin_detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        if begin_status != ResponseStatus::Ok {
            self.metrics.bump("mem_write");
            self.metrics
                .bump(&format!("mem_write.status.{}", begin_status.name()));
            return Err(self.status_error(begin_status, begin_detail, start));
        }
        for (chunk_start, data) in chunks {
            let mut within = 0usize;
            while within < data.len() {
                let end = (within + EXTERNAL_MAX_MEM_BYTES).min(data.len());
                let part = &data[within..end];
                let chunk_offset = (*chunk_start - start) as usize + within;
                let results = self.take_event_results();
                let response = self.client_call(|client| {
                    client.mem_write_chunk(time_ns, write_id, chunk_offset as u64, part, results)
                })?;
                let status = response.status;
                let detail = response.detail.clone();
                self.apply_events_or_fault(response.events)?;
                self.next_event_ns = response.next_event_ns;
                if status != ResponseStatus::Ok {
                    self.abort_pending_write(write_id);
                    self.metrics.bump("mem_write");
                    self.metrics
                        .bump(&format!("mem_write.status.{}", status.name()));
                    return Err(self.status_error(status, detail, start + chunk_offset as u64));
                }
                within = end;
            }
        }
        let results = self.take_event_results();
        let response =
            self.client_call(|client| client.mem_write_commit(time_ns, write_id, results))?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        if status != ResponseStatus::Ok {
            self.abort_pending_write(write_id);
            self.metrics.bump("mem_write");
            self.metrics
                .bump(&format!("mem_write.status.{}", status.name()));
            return Err(self.status_error(status, detail, start));
        }
        self.metrics.bump("mem_write");
        self.metrics.bump(&format!("mem_write.window.{window}"));
        self.metrics.bump("mem_write.status.ok");
        self.metrics.add("mem_write_bytes", total_len as u64);
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_write",
            format!(
                "boundary={} epoch={} window={window} offset={start:#x} len={total_len} chunked=true",
                self.id, self.epoch
            ),
        );
        Ok(())
    }

    fn abort_pending_write(&mut self, write_id: u64) {
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let call = self
            .client
            .as_mut()
            .map(|client| client.mem_write_abort(time_ns, write_id, results));
        match call {
            Some(Ok(response)) => {
                let _ = self.apply_events(response.events);
            }
            Some(Err(error)) => {
                let _ = self.record_fault(error);
            }
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn host_mem_atomic(
        &mut self,
        window: u32,
        offset: u64,
        access_size: u32,
        atomic_op: &str,
        src: Option<u64>,
        expected: Option<u64>,
        new_value: Option<u64>,
    ) -> RhetResult<u64> {
        self.ensure_armed()?;
        self.check_host_window(window, offset, u64::from(access_size))?;
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let response = self.client_call(|client| {
            client.mem_atomic(
                time_ns,
                window,
                offset,
                access_size,
                atomic_op,
                src,
                expected,
                new_value,
                results,
            )
        })?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.metrics.bump("mem_atomic");
        self.metrics.bump(&format!("mem_atomic.window.{window}"));
        self.metrics
            .bump(&format!("mem_atomic.status.{}", status.name()));
        if status != ResponseStatus::Ok {
            return Err(self.status_error(status, detail, offset));
        }
        let old = response.old.ok_or_else(|| {
            let error = RhetError::ProtocolError("mem_atomic response missing old".into());
            self.record_fault(error)
        })?;
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_atomic",
            format!(
                "boundary={} epoch={} window={window} offset={offset:#x} size={access_size} op={atomic_op}",
                self.id, self.epoch
            ),
        );
        Ok(old & atomic_width_mask(access_size))
    }
}

impl ExternalBoundaryShared {
    fn new(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        capabilities: BoundaryCapabilities,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
        timeline: Option<TimelineHandle>,
    ) -> Self {
        let adapter = connect.adapter.clone();
        let inner_id = id.clone();
        Self {
            id,
            sides,
            capabilities,
            adapter,
            inner: Mutex::new(ExternalInner::new(inner_id, connect, hello, timeline)),
        }
    }

    pub(crate) fn bind_irq_lines(&self, lines: Vec<(String, IrqLine)>) -> RhetResult<()> {
        let mut inner = self.inner.lock_or_recover();
        for (id, line) in lines {
            if let Some(irq) = inner.irqs.iter_mut().find(|irq| irq.id == id) {
                irq.irq_line = Some(line);
            }
        }
        if let Some(missing) = inner.irqs.iter().find(|irq| irq.irq_line.is_none()) {
            return Err(RhetError::RealizeFailed(format!(
                "boundary '{}': irq '{}' sink line was not resolved",
                inner.id, missing.id
            )));
        }
        Ok(())
    }

    pub(crate) fn attach_mem_bus(&self, side: BoundarySideId, bus: Arc<MemBus>) -> RhetResult<()> {
        if side != BoundarySideId::A {
            return Ok(());
        }
        let mut inner = self.inner.lock_or_recover();
        validate_side_b_coverage(&inner.id, &inner.windows, &bus)?;
        inner.local_bus = Some(bus);
        Ok(())
    }

    fn set_checker(&self, checker: Arc<dyn Checker>) {
        self.inner.lock_or_recover().checker = Some(checker);
    }

    fn metrics_snapshot(&self) -> Vec<(String, u64)> {
        self.inner.lock_or_recover().metrics.snapshot()
    }

    fn evidence(&self) -> serde_json::Value {
        let inner = self.inner.lock_or_recover();
        let metrics: serde_json::Map<String, serde_json::Value> = inner
            .metrics
            .snapshot()
            .into_iter()
            .map(|(name, value)| (name, serde_json::Value::from(value)))
            .collect();
        serde_json::json!({
            "id": self.id.as_str(),
            "kind": "external_domain",
            "adapter": inner.connect.adapter,
            "endpoint_scheme": endpoint_scheme(inner.connect.endpoint.as_deref()),
            "adapter_name": inner.adapter_name,
            "adapter_version": inner.adapter_version,
            "protocol_version": inner.protocol_version,
            "epoch": inner.epoch,
            "state": inner.state.name(),
            "faulted": inner.fault.is_some(),
            "fault_kind": inner.fault.as_ref().map(|fault| fault.kind.name()),
            "fault": inner.fault.as_ref().map(|fault| fault.canonical.clone()),
            "windows": inner
                .windows
                .iter()
                .map(|window| {
                    serde_json::json!({
                        "id": window.id,
                        "side": window.side.name(),
                        "base": window.base,
                        "size": window.size,
                        "target_base": window.target_base,
                    })
                })
                .collect::<Vec<_>>(),
            "irqs": inner
                .irqs
                .iter()
                .map(|irq| {
                    serde_json::json!({
                        "id": irq.id,
                        "line": irq.line,
                        "kind": irq.kind.name(),
                        "latched": irq.latched,
                    })
                })
                .collect::<Vec<_>>(),
            "metrics": metrics,
        })
    }
}

fn validate_side_b_coverage(
    id: &BoundaryId,
    windows: &[WindowDesc],
    bus: &MemBus,
) -> RhetResult<()> {
    let mut ranges: Vec<(u64, u64)> = bus
        .dump_mappings(None)
        .into_iter()
        .filter_map(|mapping| {
            mapping
                .base
                .checked_add(mapping.size)
                .map(|end| (mapping.base, end))
        })
        .collect();
    ranges.sort();
    for window in windows.iter().filter(|window| window.side == WindowSide::B) {
        let start = window.target_base;
        let end = start.checked_add(window.size).ok_or_else(|| {
            RhetError::RealizeFailed(format!(
                "boundary '{id}': side-b window {} target overflows",
                window.id
            ))
        })?;
        let mut cursor = start;
        for (range_start, range_end) in &ranges {
            if *range_end <= cursor {
                continue;
            }
            if *range_start > cursor {
                break;
            }
            cursor = cursor.max(*range_end);
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            return Err(RhetError::RealizeFailed(format!(
                "boundary '{id}': side-b window {} target [{start:#x}..{end:#x}) is not fully covered by side A memory bus '{}'",
                window.id, bus.id
            )));
        }
    }
    Ok(())
}

/// Side-A window view for one external-domain address window.
pub struct ExternalWindowView {
    id: UnitId,
    shared: Arc<ExternalBoundaryShared>,
    window_id: u32,
    window_size: u64,
}

impl ExternalWindowView {
    fn new(
        id: UnitId,
        shared: Arc<ExternalBoundaryShared>,
        window_id: u32,
        window_size: u64,
    ) -> Self {
        Self {
            id,
            shared,
            window_id,
            window_size,
        }
    }

    /// Window id in manifest declaration order.
    pub fn window_id(&self) -> u32 {
        self.window_id
    }
}

impl Unit for ExternalWindowView {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-boundary-external-window"
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn reset_on_domain_lifecycle(&self) -> bool {
        false
    }
}

rhetsim_kit::unit::unit_capabilities! {
    ExternalWindowView {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for ExternalWindowView {
    fn target_id(&self) -> u32 {
        self.window_id
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.window_size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut inner = self.shared.inner.lock_or_recover();
        let data = inner.host_mem_read(self.window_id, offset, width as u32)?;
        let mut buf = [0u8; 8];
        buf[..data.len()].copy_from_slice(&data);
        Ok(u64::from_le_bytes(buf))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let bytes = val.to_le_bytes();
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_mem_write(self.window_id, offset, &bytes[..width as usize])
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let mut inner = self.shared.inner.lock_or_recover();
        inner.ensure_armed()?;
        inner.check_host_window(self.window_id, offset, buf.len() as u64)?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut done = 0usize;
        while done < buf.len() {
            let chunk = (buf.len() - done).min(EXTERNAL_MAX_MEM_BYTES);
            let data = inner.host_mem_read(self.window_id, offset + done as u64, chunk as u32)?;
            buf[done..done + chunk].copy_from_slice(&data);
            done += chunk;
        }
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_bulk_write(self.window_id, offset, buf)
    }

    fn write_bulk_chunks(&self, chunks: &[(u64, &[u8])]) -> RhetResult<()> {
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_bulk_write_chunks(self.window_id, chunks)
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_mem_atomic(
            self.window_id,
            offset,
            size as u32,
            atomic_op_name(op),
            Some(src),
            None,
            None,
        )
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_mem_atomic(
            self.window_id,
            offset,
            size as u32,
            "cas",
            None,
            Some(expected),
            Some(new),
        )
    }
}

impl BoundarySync for ExternalBoundaryShared {
    fn sync(&self, time_ns: u64) -> RhetResult<()> {
        self.inner.lock_or_recover().sync_time(time_ns)
    }

    fn next_event_ns(&self) -> Option<u64> {
        self.inner.lock_or_recover().next_event_deadline()
    }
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
        let shared = Arc::new(ExternalBoundaryShared::new(
            id,
            sides,
            capabilities,
            connect,
            hello,
            None,
        ));
        Self { shared }
    }

    /// Build an external boundary plus its side-A window implementation views.
    pub fn build(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        capabilities: BoundaryCapabilities,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
        windows: Vec<(UnitId, u32)>,
        timeline: Option<TimelineHandle>,
    ) -> RhetResult<ExternalDomainBuild> {
        let shared = Arc::new(ExternalBoundaryShared::new(
            id,
            sides,
            capabilities,
            connect,
            hello,
            timeline,
        ));
        let mut window_views = Vec::with_capacity(windows.len());
        for (view_id, window_id) in windows {
            let window = shared
                .inner
                .lock_or_recover()
                .windows
                .iter()
                .find(|window| window.id == window_id)
                .cloned()
                .ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "boundary '{}': window view references unknown window {window_id}",
                        shared.id
                    ))
                })?;
            if window.side != WindowSide::A {
                return Err(RhetError::InvalidConfig(format!(
                    "boundary '{}': window {window_id} view requires a side-a window",
                    shared.id
                )));
            }
            window_views.push(ExternalWindowView::new(
                view_id,
                Arc::clone(&shared),
                window_id,
                window.size,
            ));
        }
        Ok(ExternalDomainBuild {
            boundary: ExternalDomainBoundary {
                shared: Arc::clone(&shared),
            },
            window_views,
            shared,
        })
    }

    /// Bind resolved local IRQ sink lines to the declared external IRQs.
    pub fn bind_irq_lines(&self, lines: Vec<(String, IrqLine)>) -> RhetResult<()> {
        self.shared.bind_irq_lines(lines)
    }

    /// Transport/adapter name (configured adapter).
    pub fn transport_name(&self) -> &str {
        self.shared.adapter.as_str()
    }

    /// Completed `hello` handshake epoch (0 before the first handshake).
    pub fn epoch(&self) -> u32 {
        self.shared.inner.lock_or_recover().epoch
    }

    /// Completed request/response roundtrips on the current connection.
    pub fn roundtrips(&self) -> u64 {
        self.shared
            .inner
            .lock_or_recover()
            .client
            .as_ref()
            .map(ExternalClient::roundtrips)
            .unwrap_or(0)
    }

    /// Best-effort protocol shutdown and transport/process cleanup.
    pub fn shutdown(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().shutdown()
    }
}

impl Boundary for ExternalDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.shared.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::ExternalDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.shared.capabilities
    }

    fn sides(&self) -> &[BoundarySide; 2] {
        &self.shared.sides
    }

    fn state(&self) -> BoundaryState {
        self.shared.inner.lock_or_recover().state
    }

    fn arm(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().arm()
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().quiesce()
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().reset()
    }

    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().power_states[side.index()] = state;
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

    fn sync(&mut self, time_ns: u64) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().sync_time(time_ns)
    }

    fn next_event_ns(&self) -> Option<u64> {
        self.shared.inner.lock_or_recover().next_event_deadline()
    }

    fn sync_handle(&self) -> Option<Arc<dyn BoundarySync>> {
        Some(Arc::clone(&self.shared) as Arc<dyn BoundarySync>)
    }

    fn attach_mem_bus(&mut self, side: BoundarySideId, bus: Arc<MemBus>) -> RhetResult<()> {
        self.shared.attach_mem_bus(side, bus)
    }

    fn set_checker(&mut self, checker: Arc<dyn Checker>) {
        self.shared.set_checker(checker);
    }

    fn metrics_snapshot(&self) -> Vec<(String, u64)> {
        self.shared.metrics_snapshot()
    }

    fn evidence(&self) -> Option<serde_json::Value> {
        Some(self.shared.evidence())
    }
}

impl Drop for ExternalDomainBoundary {
    fn drop(&mut self) {
        let _ = self.shared.inner.lock_or_recover().shutdown();
    }
}

#[cfg(test)]
mod next_event_tests {
    use super::*;

    fn external_inner() -> ExternalInner {
        let connect = ExternalConnectConfig {
            adapter: "test_double".into(),
            endpoint: Some("inproc".into()),
            command: None,
            timeout: std::time::Duration::from_millis(100),
            test_double: Default::default(),
        };
        let hello = ExternalHelloRequest {
            op: "hello".into(),
            time_ns: 0,
            protocol_version: 1,
            boundary_id: "ext0".into(),
            adapter: "test_double".into(),
            capabilities: vec!["sync".into()],
            windows: Vec::new(),
            irqs: Vec::new(),
            epoch: 0,
            event_results: Vec::new(),
        };
        ExternalInner::new(BoundaryId::new("ext0"), connect, hello, None)
    }

    #[test]
    fn next_event_deadline_is_armed_future_and_healthy_only() {
        let mut inner = external_inner();
        inner.next_event_ns = Some(10);
        inner.time_ns = 0;
        assert_eq!(
            inner.next_event_deadline(),
            None,
            "Created state hides deadline"
        );

        inner.state = BoundaryState::Armed;
        assert_eq!(inner.next_event_deadline(), Some(10));
        inner.time_ns = 10;
        assert_eq!(
            inner.next_event_deadline(),
            None,
            "deadline <= now is stale"
        );
        inner.time_ns = 11;
        assert_eq!(inner.next_event_deadline(), None, "deadline < now is stale");

        inner.time_ns = 0;
        inner.next_event_ns = Some(12);
        inner.fault = Some(ExternalFault {
            kind: ExternalFaultKind::ProtocolError,
            message: "injected".into(),
            canonical: "external protocol error".into(),
        });
        assert_eq!(inner.next_event_deadline(), None, "fault hides deadline");
    }
}
