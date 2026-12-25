//! Boundary contract types shared by manifests, the realizer and the CLI.
//!
//! A boundary is the only interaction surface between two domains. It is
//! owned by the platform (or, later, by a composite component), not by either
//! domain; its side views are registered in the domains. Concrete boundary
//! runtimes (`ChannelBoundary`, `DeclarativeBoundary` and the cross-cutting
//! kinds) live in `rhetsim-realizer`; this crate keeps the contract only.

use crate::power::{DomainPowerState, PowerAction};
use crate::registry::DomainPath;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::checker::Checker;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::qos::{QosCompletion, QosProfile, QosRequest};
use rhetsim_core::security::MemSecurity;
use rhetsim_core::unit::UnitId;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

/// Default MMIO window size of one Channel side.
pub const CHANNEL_WINDOW_SIZE: u64 = 0x1000;
/// Minimum MMIO window size covering the Channel register block.
pub const CHANNEL_WINDOW_MIN: u64 = 0x40;
/// Number of shared data registers.
pub const CHANNEL_DATA_REGS: usize = 8;
/// STATUS register: bit 0 is the side-local pending IRQ.
pub const CHANNEL_REG_STATUS: u64 = 0x20;
/// DOORBELL register: writing it raises the peer IRQ.
pub const CHANNEL_REG_DOORBELL: u64 = 0x24;
/// IRQ_ACK register: writing it clears the side-local IRQ.
pub const CHANNEL_REG_IRQ_ACK: u64 = 0x28;
/// ID/CAPS register (read-only).
pub const CHANNEL_REG_ID: u64 = 0x2C;
/// Power request register (write-only, side-local).
pub const CHANNEL_REG_POWER_REQ: u64 = 0x30;
/// Power completion status register (read-only, side-local).
pub const CHANNEL_REG_POWER_STATUS: u64 = 0x34;
/// Power status acknowledge register (write-only).
pub const CHANNEL_REG_POWER_ACK: u64 = 0x38;
/// Peer-domain power state register (read-only).
pub const CHANNEL_REG_POWER_STATE: u64 = 0x3C;
/// Status bit: the side has a pending peer doorbell.
pub const CHANNEL_STATUS_IRQ: u32 = 1 << 0;
/// Read-only identification value ("CHNL" little-endian).
pub const CHANNEL_ID: u32 = 0x4348_4E4C;

/// Phase of the side-local guest power-request mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryPowerPhase {
    /// No request or completion is latched.
    Idle,
    /// The request has been queued and not yet serviced.
    Pending,
    /// The request completed; the result is latched until ACK.
    Done,
}

impl BoundaryPowerPhase {
    /// Stable 2-bit code used by the guest status register.
    pub const fn code(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Pending => 1,
            Self::Done => 2,
        }
    }
}

/// Result of a guest power request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryPowerResult {
    /// The transition completed.
    Ok,
    /// The PowerGrant did not authorize the request.
    Denied,
    /// A transition is already in progress.
    Busy,
    /// The requested transition is invalid from the current state.
    InvalidState,
    /// The boot path does not support this target or action.
    NotSupported,
    /// The target domain could not be resolved.
    BadTarget,
    /// Applying the transition failed.
    Error,
}

impl BoundaryPowerResult {
    /// Stable 3-bit code used by the guest status register.
    pub const fn code(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Denied => 1,
            Self::Busy => 2,
            Self::InvalidState => 3,
            Self::NotSupported => 4,
            Self::BadTarget => 5,
            Self::Error => 6,
        }
    }

    /// Stable lower-case name used by logs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Denied => "denied",
            Self::Busy => "busy",
            Self::InvalidState => "invalid_state",
            Self::NotSupported => "not_supported",
            Self::BadTarget => "bad_target",
            Self::Error => "error",
        }
    }
}

/// A guest power request drained from a boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryPowerRequest {
    /// Boundary that carries the request.
    pub boundary: BoundaryId,
    /// Side that wrote the request.
    pub side: BoundarySideId,
    /// Requested action.
    pub action: PowerAction,
    /// Guest sequence echoed in the completion.
    pub sequence: u8,
}

/// Completion written back into a boundary's side-local status latch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundaryPowerCompletion {
    /// Side that issued the request.
    pub side: BoundarySideId,
    /// Raw action code, including invalid codes 5..7.
    pub action_code: u8,
    /// Guest sequence.
    pub sequence: u8,
    /// Completion result.
    pub result: BoundaryPowerResult,
}

/// Encode the guest-visible POWER_STATUS word.
pub fn encode_power_status(
    phase: BoundaryPowerPhase,
    result: BoundaryPowerResult,
    action_code: u8,
    sequence: u8,
) -> u32 {
    (phase.code() as u32)
        | ((result.code() as u32) << 2)
        | ((action_code as u32) << 5)
        | ((sequence as u32) << 8)
}

/// Platform-unique boundary identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundaryId(String);

impl BoundaryId {
    /// Create a boundary id.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Borrow the id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BoundaryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Side of a two-sided boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoundarySideId {
    /// First side (A).
    A,
    /// Second side (B).
    B,
}

impl BoundarySideId {
    /// Array index of this side.
    pub fn index(self) -> usize {
        match self {
            Self::A => 0,
            Self::B => 1,
        }
    }

    /// The other side.
    pub fn peer(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    /// Stable lower-case name used by CLI output and diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}

/// Boundary capability bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BoundaryCapabilities(u16);

impl BoundaryCapabilities {
    /// Address windows into the boundary shared state.
    pub const ADDRESS_WINDOW: Self = Self(1 << 0);
    /// IRQ routes between the two sides.
    pub const IRQ_ROUTE: Self = Self(1 << 1);
    /// Boundary-owned shared registers/queues.
    pub const SHARED_STATE: Self = Self(1 << 2);
    /// Explicit cross-scope ordering mode.
    pub const SYNC: Self = Self(1 << 3);
    /// DMA requester/translation port.
    pub const DMA_PORT: Self = Self(1 << 4);
    /// Power-control requests (submitted to the platform PowerManager).
    pub const POWER_CONTROL: Self = Self(1 << 5);
    /// Function-level reset (PCIe FLR) routed through the boundary.
    pub const FUNCTION_RESET: Self = Self(1 << 6);
    /// Fabric/NoC address window.
    pub const FABRIC_WINDOW: Self = Self(1 << 7);
    /// Fabric/NoC QoS declaration.
    pub const QOS: Self = Self(1 << 8);
    /// IOVA translation domain (SMMU/MPU test double).
    pub const TRANSLATION: Self = Self(1 << 9);
    /// IRQ/MSI remap domain (ITS test double).
    pub const IRQ_REMAP: Self = Self(1 << 10);
    /// Secure/non-secure boundary.
    pub const SECURITY: Self = Self(1 << 11);
    /// The data path is owned by an adapter/device behind the boundary.
    pub const DECLARATIVE_PATH: Self = Self(1 << 12);
    /// Coherency protocol declaration (CXL.cache / coherent die-to-die).
    pub const COHERENCY: Self = Self(1 << 13);

    /// Test whether all bits in `other` are present.
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Stable capability names, in a fixed order.
    pub fn names(self) -> Vec<&'static str> {
        const NAMES: [(BoundaryCapabilities, &str); 14] = [
            (BoundaryCapabilities::ADDRESS_WINDOW, "address_window"),
            (BoundaryCapabilities::IRQ_ROUTE, "irq_route"),
            (BoundaryCapabilities::SHARED_STATE, "shared_state"),
            (BoundaryCapabilities::SYNC, "sync"),
            (BoundaryCapabilities::DMA_PORT, "dma_port"),
            (BoundaryCapabilities::POWER_CONTROL, "power_control"),
            (BoundaryCapabilities::FUNCTION_RESET, "function_reset"),
            (BoundaryCapabilities::FABRIC_WINDOW, "fabric_window"),
            (BoundaryCapabilities::QOS, "qos"),
            (BoundaryCapabilities::TRANSLATION, "translation"),
            (BoundaryCapabilities::IRQ_REMAP, "irq_remap"),
            (BoundaryCapabilities::SECURITY, "security"),
            (BoundaryCapabilities::DECLARATIVE_PATH, "declarative_path"),
            (BoundaryCapabilities::COHERENCY, "coherency"),
        ];
        NAMES
            .iter()
            .filter(|(cap, _)| self.contains(*cap))
            .map(|(_, name)| *name)
            .collect()
    }
}

impl std::ops::BitOr for BoundaryCapabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for BoundaryCapabilities {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Boundary implementation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryKind {
    /// MMIO windows plus shared state and bidirectional IRQ routes.
    Channel,
    /// PCIe function connecting a host domain to an adapter-owned child
    /// device domain (F1.12, adapter-first: config/BAR/MSI/DMA data paths
    /// stay in the existing PCI host model).
    PcieFunction,
    /// One port of a multi-port Fabric/NoC (the Fabric itself is a domain).
    FabricPort,
    /// IOVA translation domain (SMMU/MPU test double).
    TranslationDomain,
    /// IRQ/MSI remap domain (ITS/vGIC test double).
    IrqDomain,
    /// Secure/non-secure boundary.
    SecurityDomain,
    /// Boundary to an external simulator domain (QEMU/SystemC/RTL).
    ExternalDomain,
    /// CXL-attached domain boundary (declaration/interface in A7.3b).
    Cxl,
    /// Die-to-die chiplet boundary (declaration/interface in A7.3b).
    Chiplet,
}

impl BoundaryKind {
    /// Stable manifest/CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::PcieFunction => "pcie_function",
            Self::FabricPort => "fabric_port",
            Self::TranslationDomain => "translation_domain",
            Self::IrqDomain => "irq_domain",
            Self::SecurityDomain => "security_domain",
            Self::ExternalDomain => "external_domain",
            Self::Cxl => "cxl",
            Self::Chiplet => "chiplet",
        }
    }

    /// Capabilities supported by this kind.
    pub fn capabilities(self) -> BoundaryCapabilities {
        match self {
            Self::Channel => {
                BoundaryCapabilities::ADDRESS_WINDOW
                    | BoundaryCapabilities::IRQ_ROUTE
                    | BoundaryCapabilities::SHARED_STATE
                    | BoundaryCapabilities::SYNC
                    | BoundaryCapabilities::POWER_CONTROL
            }
            Self::PcieFunction => {
                BoundaryCapabilities::FUNCTION_RESET
                    | BoundaryCapabilities::SYNC
                    | BoundaryCapabilities::POWER_CONTROL
                    | BoundaryCapabilities::DECLARATIVE_PATH
            }
            Self::FabricPort => BoundaryCapabilities::FABRIC_WINDOW | BoundaryCapabilities::SYNC,
            Self::TranslationDomain => {
                BoundaryCapabilities::TRANSLATION | BoundaryCapabilities::SYNC
            }
            Self::IrqDomain => BoundaryCapabilities::IRQ_REMAP | BoundaryCapabilities::SYNC,
            Self::SecurityDomain => BoundaryCapabilities::SECURITY | BoundaryCapabilities::SYNC,
            Self::ExternalDomain => BoundaryCapabilities::SYNC,
            Self::Cxl => {
                BoundaryCapabilities::ADDRESS_WINDOW
                    | BoundaryCapabilities::SYNC
                    | BoundaryCapabilities::DECLARATIVE_PATH
            }
            Self::Chiplet => {
                BoundaryCapabilities::FABRIC_WINDOW
                    | BoundaryCapabilities::SYNC
                    | BoundaryCapabilities::DECLARATIVE_PATH
            }
        }
    }
}

/// Runtime lifecycle state of a boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryState {
    /// Constructed but not yet wired into both domains.
    Created,
    /// Both side views are registered and the boundary accepts requests.
    Armed,
    /// Requests are quiesced; shared state is retained.
    Quiesced,
}

impl BoundaryState {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Armed => "armed",
            Self::Quiesced => "quiesced",
        }
    }
}

/// Runtime metadata for one side of a boundary.
#[derive(Debug, Clone)]
pub struct BoundarySide {
    /// Side id (A/B).
    pub id: BoundarySideId,
    /// Domain that hosts the side view.
    pub domain: DomainPath,
    /// Qualified view unit id in that domain; `None` for viewless boundaries.
    pub view: Option<UnitId>,
    /// Window base in the side domain.
    pub window_base: u64,
    /// Window size in bytes.
    pub window_size: u64,
    /// IRQ line on this side's controller.
    pub irq: Option<u32>,
    /// Qualified unit exposing the IRQ sink on this side.
    pub irq_sink: Option<UnitId>,
}

/// Read-only observation of a boundary, used by boot sequencing and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryProbe {
    /// Read one Channel shared data register from the boundary-owned state.
    DataRegister {
        /// Register index (0..CHANNEL_DATA_REGS).
        index: u8,
    },
    /// Read the deterministic round-trip count of an external-domain test double.
    ExternalRoundTrips,
}

/// Shared synchronization handle for boundaries that participate in virtual
/// time advancement (external simulator domains).
pub trait BoundarySync: Send + Sync {
    /// Synchronize the boundary to `time_ns` and apply inbound events.
    fn sync(&self, time_ns: u64) -> RhetResult<()>;
    /// Earliest pending inbound event time, if known.
    fn next_event_ns(&self) -> Option<u64>;
}

/// Optional power mailbox/state capability of a boundary.
pub trait BoundaryPowerOps: Send {
    /// Drain guest power requests.
    fn take_power_requests(&mut self) -> RhetResult<Vec<BoundaryPowerRequest>> {
        Ok(Vec::new())
    }
    /// Latch a power completion into the requesting side's status register.
    fn complete_power_request(&mut self, _completion: BoundaryPowerCompletion) -> RhetResult<()> {
        Err(RhetError::NotSupported("boundary power completion"))
    }
    /// Publish the peer domain's power state for `side`'s POWER_STATE read.
    fn set_power_state(
        &mut self,
        _side: BoundarySideId,
        _state: DomainPowerState,
    ) -> RhetResult<()> {
        Err(RhetError::NotSupported("boundary power state"))
    }
}

/// Optional observation-probe capability of a boundary.
pub trait BoundaryProbeOps: Send {
    /// Read a boundary-owned observation without consuming protocol state.
    fn probe(&self, _side: BoundarySideId, _probe: &BoundaryProbe) -> RhetResult<u64> {
        Err(RhetError::NotSupported("boundary probe"))
    }
}

/// Optional QoS contract/timed-adapter capability of a boundary.
pub trait BoundaryQosOps: Send {
    /// Runtime timed QoS adapter of fabric-port boundaries.
    fn timed_qos(&self) -> Option<std::sync::Arc<rhetsim_core::qos::TimedQosAdapter>> {
        None
    }
    /// Declared QoS timing profile, when this boundary enforces one.
    fn qos_profile(&self) -> Option<QosProfile> {
        None
    }
    /// Plan deterministic request completions against this boundary's QoS
    /// contract/test double.
    fn qos_plan(&self, _requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>> {
        Err(RhetError::NotSupported("boundary QoS"))
    }
    /// Declarative traffic class label for this boundary's QoS traffic.
    fn qos_class(&self) -> Option<&str> {
        None
    }
}

/// Optional security-world capability of a boundary.
pub trait BoundarySecurityOps: Send {
    /// Security world presented on a side.
    fn security_world(&self, _side: BoundarySideId) -> RhetResult<MemSecurity> {
        Err(RhetError::NotSupported("boundary security world"))
    }
}

/// Optional function-level reset capability of a boundary.
pub trait BoundaryFunctionResetOps: Send {
    /// Function-level reset (PCIe FLR), not a domain or device reset.
    fn reset_function(&mut self, _side: BoundarySideId) -> RhetResult<()> {
        Err(RhetError::NotSupported("boundary function reset"))
    }
}

/// A platform-owned cross-domain interaction surface.
pub trait Boundary: Send {
    /// Boundary id.
    fn id(&self) -> &BoundaryId;
    /// Boundary kind.
    fn kind(&self) -> BoundaryKind;
    /// Capabilities supported by this instance.
    fn capabilities(&self) -> BoundaryCapabilities;
    /// The two sides, in A/B order.
    fn sides(&self) -> &[BoundarySide; 2];
    /// Current lifecycle state.
    fn state(&self) -> BoundaryState;
    /// Arm the boundary after both side views are realized.
    fn arm(&mut self) -> RhetResult<()>;
    /// Quiesce boundary requests.
    fn quiesce(&mut self) -> RhetResult<()>;
    /// Clear shared state and deassert outstanding IRQ lines.
    fn reset(&mut self) -> RhetResult<()>;

    /// Optional power capability accessor.
    fn power_ops(&mut self) -> Option<&mut dyn BoundaryPowerOps> {
        None
    }

    /// Optional probe capability accessor.
    fn probe_ops(&self) -> Option<&dyn BoundaryProbeOps> {
        None
    }

    /// Optional QoS capability accessor.
    fn qos_ops(&self) -> Option<&dyn BoundaryQosOps> {
        None
    }

    /// Optional security capability accessor.
    fn security_ops(&self) -> Option<&dyn BoundarySecurityOps> {
        None
    }

    /// Optional function-reset capability accessor.
    fn function_reset_ops(&mut self) -> Option<&mut dyn BoundaryFunctionResetOps> {
        None
    }

    /// Drain guest power requests; boundary kinds without a power mailbox
    /// return an empty list.
    fn take_power_requests(&mut self) -> RhetResult<Vec<BoundaryPowerRequest>> {
        match self.power_ops() {
            Some(ops) => ops.take_power_requests(),
            None => Ok(Vec::new()),
        }
    }

    /// Latch a power completion into the requesting side's status register.
    fn complete_power_request(&mut self, completion: BoundaryPowerCompletion) -> RhetResult<()> {
        match self.power_ops() {
            Some(ops) => ops.complete_power_request(completion),
            None => Err(RhetError::NotSupported("boundary power completion")),
        }
    }

    /// Publish the peer domain's power state for `side`'s POWER_STATE read.
    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        match self.power_ops() {
            Some(ops) => ops.set_power_state(side, state),
            None => Err(RhetError::NotSupported("boundary power state")),
        }
    }

    /// Read a boundary-owned observation without consuming protocol state.
    fn probe(&self, side: BoundarySideId, probe: &BoundaryProbe) -> RhetResult<u64> {
        match self.probe_ops() {
            Some(ops) => ops.probe(side, probe),
            None => Err(RhetError::NotSupported("boundary probe")),
        }
    }

    /// Runtime timed QoS adapter of fabric-port boundaries (A3); other
    /// boundary kinds return `None`.
    fn timed_qos(&self) -> Option<std::sync::Arc<rhetsim_core::qos::TimedQosAdapter>> {
        self.qos_ops().and_then(|ops| ops.timed_qos())
    }

    /// Function-level reset (PCIe FLR), not a domain or device reset.
    fn reset_function(&mut self, side: BoundarySideId) -> RhetResult<()> {
        match self.function_reset_ops() {
            Some(ops) => ops.reset_function(side),
            None => Err(RhetError::NotSupported("boundary function reset")),
        }
    }

    /// Declared QoS timing profile, when this boundary enforces one.
    fn qos_profile(&self) -> Option<QosProfile> {
        self.qos_ops().and_then(|ops| ops.qos_profile())
    }

    /// Plan deterministic request completions against this boundary's QoS
    /// contract/test double.
    fn qos_plan(&self, requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>> {
        match self.qos_ops() {
            Some(ops) => ops.qos_plan(requests),
            None => Err(RhetError::NotSupported("boundary QoS")),
        }
    }

    /// Declarative traffic class label for this boundary's QoS traffic.
    fn qos_class(&self) -> Option<&str> {
        self.qos_ops().and_then(|ops| ops.qos_class())
    }

    /// Security world presented on a side.
    fn security_world(&self, side: BoundarySideId) -> RhetResult<MemSecurity> {
        match self.security_ops() {
            Some(ops) => ops.security_world(side),
            None => Err(RhetError::NotSupported("boundary security world")),
        }
    }

    /// Synchronize boundary state to virtual time `time_ns` (quantum/step
    /// boundary and before idle advancement). Boundaries without external
    /// time are no-ops.
    fn sync(&mut self, _time_ns: u64) -> RhetResult<()> {
        Ok(())
    }

    /// Earliest pending boundary event time that constrains idle advancement.
    fn next_event_ns(&self) -> Option<u64> {
        None
    }

    /// Shared sync handle usable from runtime polling closures.
    fn sync_handle(&self) -> Option<Arc<dyn BoundarySync>> {
        None
    }

    /// Attach the local side A memory bus (external domain local-memory
    /// events and side-B target coverage validation).
    fn attach_mem_bus(&mut self, _side: BoundarySideId, _bus: Arc<MemBus>) -> RhetResult<()> {
        Ok(())
    }

    /// Attach the shared access checker for protocol/boundary violations.
    fn set_checker(&mut self, _checker: Arc<dyn Checker>) {}

    /// Boundary-owned counter snapshot for metrics/evidence.
    fn metrics_snapshot(&self) -> Vec<(String, u64)> {
        Vec::new()
    }

    /// Boundary-specific evidence JSON (external adapter metadata/state).
    fn evidence(&self) -> Option<serde_json::Value> {
        None
    }
}
