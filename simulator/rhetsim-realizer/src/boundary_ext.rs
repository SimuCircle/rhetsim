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
    Boundary, BoundaryCapabilities, BoundaryFunctionResetOps, BoundaryId, BoundaryKind,
    BoundaryPowerOps, BoundaryProbe, BoundaryProbeOps, BoundaryQosOps, BoundarySecurityOps,
    BoundarySide, BoundarySideId, BoundaryState, BoundarySync, DomainPath, DomainPowerState,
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

mod external;
mod fabric;
mod irq_domain;
mod pcie_function;
mod security;
mod translation;

pub(crate) use external::ExternalBoundaryShared;
pub use external::{ExternalDomainBoundary, ExternalDomainBuild, ExternalWindowView};
pub use fabric::{FabricPortBoundary, FabricRoute};
pub use irq_domain::{IrqDomainBoundary, IrqDomainState, IrqRoute, RemapMsiSender};
pub use pcie_function::{FunctionResetSink, PcieFunctionBoundary, PcieFunctionRouting};
pub use security::SecurityBoundary;
pub use translation::TranslationDomainBoundary;
