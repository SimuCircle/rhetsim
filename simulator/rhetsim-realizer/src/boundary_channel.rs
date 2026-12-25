//! Concrete boundary runtimes (moved from `rhetsim-kit`).
//!
//! The platform owns one of these per manifest boundary: the shared-register
//! [`ChannelBoundary`] with its side views, and the protocol-free
//! [`DeclarativeBoundary`] for boundary kinds whose data plane lives in a
//! component adapter. Boundary contracts (`Boundary` trait and value types)
//! stay in `rhetsim-kit`.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitId};
use rhetsim_kit::boundary::{
    CHANNEL_DATA_REGS, CHANNEL_ID, CHANNEL_REG_DOORBELL, CHANNEL_REG_ID, CHANNEL_REG_IRQ_ACK,
    CHANNEL_REG_POWER_ACK, CHANNEL_REG_POWER_REQ, CHANNEL_REG_POWER_STATE,
    CHANNEL_REG_POWER_STATUS, CHANNEL_REG_STATUS, CHANNEL_STATUS_IRQ,
};
use rhetsim_kit::{
    encode_power_status, Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind,
    BoundaryPowerCompletion, BoundaryPowerOps, BoundaryPowerPhase, BoundaryPowerRequest,
    BoundaryPowerResult, BoundaryProbe, BoundaryProbeOps, BoundarySide, BoundarySideId,
    BoundaryState, DomainPowerState, PowerAction,
};
use std::sync::{Arc, Mutex};

/// One queued power request in the boundary-owned shared state.
#[derive(Debug, Clone, Copy)]
struct ChannelPowerRequest {
    action: PowerAction,
    sequence: u8,
}

/// Boundary-owned Channel protocol state.  Side views only hold a handle to
/// this single object; they do not keep independent protocol state.
struct ChannelShared {
    data: [u32; CHANNEL_DATA_REGS],
    pending: [bool; 2],
    lines: [Option<IrqLine>; 2],
    power_requests: [Option<ChannelPowerRequest>; 2],
    power_status: [Option<BoundaryPowerCompletion>; 2],
    power_state: [DomainPowerState; 2],
}

impl ChannelShared {
    fn new() -> Self {
        Self {
            data: [0; CHANNEL_DATA_REGS],
            pending: [false; 2],
            lines: [None, None],
            power_requests: [None, None],
            power_status: [None, None],
            power_state: [DomainPowerState::On; 2],
        }
    }

    fn status(&self, side: BoundarySideId) -> u32 {
        if self.pending[side.index()] {
            CHANNEL_STATUS_IRQ
        } else {
            0
        }
    }

    fn queue_power_request(&mut self, side: BoundarySideId, action_code: u8, sequence: u8) {
        let index = side.index();
        if self.power_requests[index].is_some() {
            self.power_status[index] = Some(BoundaryPowerCompletion {
                side,
                action_code,
                sequence,
                result: BoundaryPowerResult::Busy,
            });
            return;
        }
        let Some(action) = PowerAction::from_code(action_code) else {
            self.power_status[index] = Some(BoundaryPowerCompletion {
                side,
                action_code,
                sequence,
                result: BoundaryPowerResult::NotSupported,
            });
            return;
        };
        self.power_requests[index] = Some(ChannelPowerRequest { action, sequence });
        self.power_status[index] = None;
    }

    fn power_status(&self, side: BoundarySideId) -> u32 {
        let index = side.index();
        if let Some(completion) = self.power_status[index] {
            return encode_power_status(
                BoundaryPowerPhase::Done,
                completion.result,
                completion.action_code,
                completion.sequence,
            );
        }
        if let Some(request) = self.power_requests[index] {
            return encode_power_status(
                BoundaryPowerPhase::Pending,
                BoundaryPowerResult::Ok,
                request.action.code(),
                request.sequence,
            );
        }
        encode_power_status(BoundaryPowerPhase::Idle, BoundaryPowerResult::Ok, 0, 0)
    }

    fn ack_power_status(&mut self, side: BoundarySideId) {
        self.power_status[side.index()] = None;
    }

    fn set_line(&mut self, side: BoundarySideId, line: IrqLine) -> Option<IrqLine> {
        let index = side.index();
        let was_pending = self.pending[index];
        self.lines[index] = Some(line);
        if was_pending {
            self.lines[index].clone()
        } else {
            None
        }
    }

    fn doorbell(&mut self, side: BoundarySideId) -> Option<IrqLine> {
        let peer = side.peer().index();
        if self.pending[peer] {
            return None;
        }
        self.pending[peer] = true;
        self.lines[peer].clone()
    }

    fn ack(&mut self, side: BoundarySideId) -> Option<IrqLine> {
        let index = side.index();
        if !self.pending[index] {
            return None;
        }
        self.pending[index] = false;
        self.lines[index].clone()
    }

    fn reset(&mut self) -> Vec<IrqLine> {
        let mut lower = Vec::new();
        for index in 0..2 {
            if self.pending[index] {
                if let Some(line) = &self.lines[index] {
                    lower.push(line.clone());
                }
            }
        }
        self.data = [0; CHANNEL_DATA_REGS];
        self.pending = [false; 2];
        self.power_requests = [None, None];
        self.power_status = [None, None];
        self.power_state = [DomainPowerState::On; 2];
        lower
    }
}

fn lock_shared<'a>(
    shared: &'a Arc<Mutex<ChannelShared>>,
) -> std::sync::MutexGuard<'a, ChannelShared> {
    shared.lock_or_recover()
}

fn reset_shared(shared: &Arc<Mutex<ChannelShared>>) -> RhetResult<()> {
    let lines = lock_shared(shared).reset();
    let mut first_error = None;
    for line in lines {
        if let Err(error) = line.lower() {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Domain-local MMIO window and IRQ source of one Channel side.
struct ChannelView {
    id: UnitId,
    side: BoundarySideId,
    window_size: u64,
    shared: Arc<Mutex<ChannelShared>>,
}

impl ChannelView {
    fn new(
        id: UnitId,
        side: BoundarySideId,
        window_size: u64,
        shared: Arc<Mutex<ChannelShared>>,
    ) -> Self {
        Self {
            id,
            side,
            window_size,
            shared,
        }
    }
}

impl Unit for ChannelView {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-boundary-channel-view"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
            let pending_line = lock_shared(&self.shared).set_line(self.side, line);
            if let Some(line) = pending_line {
                line.raise()?;
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        reset_shared(&self.shared)
    }

    fn reset_on_domain_lifecycle(&self) -> bool {
        false
    }
}

rhetsim_kit::unit::unit_capabilities! {
    ChannelView {
        mem_target: |this| {
            Some(this)
        },
        irq_source_descs: |_this| Some({
            static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
    }
}

impl MemTarget for ChannelView {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.window_size
    }

    fn read(&self, offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        let data_end = CHANNEL_DATA_REGS as u64 * 4;
        if offset < data_end {
            if !offset.is_multiple_of(4) {
                return Ok(0);
            }
            let shared = lock_shared(&self.shared);
            return Ok(shared.data[(offset / 4) as usize] as u64);
        }
        let shared = lock_shared(&self.shared);
        Ok(match offset {
            CHANNEL_REG_STATUS => shared.status(self.side) as u64,
            CHANNEL_REG_POWER_STATUS => shared.power_status(self.side) as u64,
            CHANNEL_REG_POWER_STATE => shared.power_state[self.side.index()].code() as u64,
            CHANNEL_REG_ID => CHANNEL_ID as u64,
            _ => 0,
        })
    }

    fn write(&self, offset: u64, _size: MemAccessSize, value: u64) -> RhetResult<()> {
        let data_end = CHANNEL_DATA_REGS as u64 * 4;
        if offset < data_end {
            if offset.is_multiple_of(4) {
                let mut shared = lock_shared(&self.shared);
                shared.data[(offset / 4) as usize] = value as u32;
            }
            return Ok(());
        }
        match offset {
            CHANNEL_REG_DOORBELL => {
                let line = lock_shared(&self.shared).doorbell(self.side);
                if let Some(line) = line {
                    line.raise()?;
                }
            }
            CHANNEL_REG_IRQ_ACK => {
                let line = lock_shared(&self.shared).ack(self.side);
                if let Some(line) = line {
                    line.lower()?;
                }
            }
            CHANNEL_REG_POWER_REQ => {
                let action_code = (value & 0x7) as u8;
                let sequence = ((value >> 8) & 0xFF) as u8;
                lock_shared(&self.shared).queue_power_request(self.side, action_code, sequence);
            }
            CHANNEL_REG_POWER_ACK if value & 1 != 0 => {
                lock_shared(&self.shared).ack_power_status(self.side);
            }
            _ => {}
        }
        Ok(())
    }
}

/// The Channel reference boundary.
pub struct ChannelBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    shared: Arc<Mutex<ChannelShared>>,
    state: BoundaryState,
}

/// Runtime pieces produced by [`ChannelBoundary::build`].
pub struct ChannelBuild {
    /// The boundary object owned by the platform.
    pub boundary: ChannelBoundary,
    /// The two domain-local side views, in A/B order.
    pub views: [Box<dyn Unit>; 2],
}

impl ChannelBoundary {
    /// Build a Channel boundary and its two side views.
    pub fn build(id: BoundaryId, sides: [BoundarySide; 2]) -> RhetResult<ChannelBuild> {
        let shared = Arc::new(Mutex::new(ChannelShared::new()));
        let [side_a, side_b] = sides.clone();
        let view_a_id = side_a.view.clone().ok_or_else(|| {
            RhetError::InvalidConfig(format!("channel boundary '{id}' side a has no view id"))
        })?;
        let view_b_id = side_b.view.clone().ok_or_else(|| {
            RhetError::InvalidConfig(format!("channel boundary '{id}' side b has no view id"))
        })?;
        let view_a: Box<dyn Unit> = Box::new(ChannelView::new(
            view_a_id,
            BoundarySideId::A,
            side_a.window_size,
            Arc::clone(&shared),
        ));
        let view_b: Box<dyn Unit> = Box::new(ChannelView::new(
            view_b_id,
            BoundarySideId::B,
            side_b.window_size,
            Arc::clone(&shared),
        ));
        Ok(ChannelBuild {
            boundary: Self {
                id,
                sides,
                shared,
                state: BoundaryState::Created,
            },
            views: [view_a, view_b],
        })
    }
}

impl Boundary for ChannelBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::Channel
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
        match self.state {
            BoundaryState::Created | BoundaryState::Quiesced => {
                self.state = BoundaryState::Armed;
                Ok(())
            }
            BoundaryState::Armed => Err(RhetError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            ))),
        }
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        match self.state {
            BoundaryState::Armed => {
                self.state = BoundaryState::Quiesced;
                Ok(())
            }
            _ => Err(RhetError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            ))),
        }
    }

    fn reset(&mut self) -> RhetResult<()> {
        reset_shared(&self.shared)
    }

    fn power_ops(&mut self) -> Option<&mut dyn BoundaryPowerOps> {
        Some(self)
    }

    fn probe_ops(&self) -> Option<&dyn BoundaryProbeOps> {
        Some(self)
    }
}

impl BoundaryPowerOps for ChannelBoundary {
    fn take_power_requests(&mut self) -> RhetResult<Vec<BoundaryPowerRequest>> {
        let mut shared = lock_shared(&self.shared);
        let mut requests = Vec::new();
        for side in [BoundarySideId::A, BoundarySideId::B] {
            if let Some(request) = shared.power_requests[side.index()].take() {
                requests.push(BoundaryPowerRequest {
                    boundary: self.id.clone(),
                    side,
                    action: request.action,
                    sequence: request.sequence,
                });
            }
        }
        Ok(requests)
    }

    fn complete_power_request(&mut self, completion: BoundaryPowerCompletion) -> RhetResult<()> {
        lock_shared(&self.shared).power_status[completion.side.index()] = Some(completion);
        Ok(())
    }

    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        lock_shared(&self.shared).power_state[side.index()] = state;
        Ok(())
    }
}

impl BoundaryProbeOps for ChannelBoundary {
    fn probe(&self, _side: BoundarySideId, probe: &BoundaryProbe) -> RhetResult<u64> {
        match probe {
            BoundaryProbe::DataRegister { index } => {
                let shared = lock_shared(&self.shared);
                shared
                    .data
                    .get(usize::from(*index))
                    .copied()
                    .map(u64::from)
                    .ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "boundary '{}': data register {} is out of range",
                            self.id, index
                        ))
                    })
            }
            BoundaryProbe::ExternalRoundTrips => Err(RhetError::NotSupported(
                "channel boundary has no external round trips",
            )),
        }
    }
}

/// Declarative boundary: relationship, lifecycle and power state only.
///
/// The data path stays in the adapter/device: a PCIe function's config
/// space/BARs/MSI-X/DMA/FLR (F1.12) or the K230 vendor IPCM mailbox/shared
/// memory (F1.13). The boundary does not advertise capabilities it does not
/// route.
pub struct DeclarativeBoundary {
    id: BoundaryId,
    kind: BoundaryKind,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    power_states: [DomainPowerState; 2],
    capabilities: BoundaryCapabilities,
}

impl DeclarativeBoundary {
    /// Build a declarative boundary of `kind` with that kind's capabilities.
    pub fn new(kind: BoundaryKind, id: BoundaryId, sides: [BoundarySide; 2]) -> Self {
        Self {
            id,
            kind,
            sides,
            state: BoundaryState::Created,
            power_states: [DomainPowerState::On; 2],
            capabilities: kind.capabilities(),
        }
    }

    /// Override the advertised capabilities (used for CXL/Chiplet dynamic
    /// declaration flags).
    pub fn with_capabilities(mut self, capabilities: BoundaryCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Build the declarative channel used by EM-1: the vendor IPCM data path
    /// remains in the machine, so only sync and power control are modeled.
    pub fn declarative_channel(id: BoundaryId, sides: [BoundarySide; 2]) -> Self {
        Self {
            id,
            kind: BoundaryKind::Channel,
            sides,
            state: BoundaryState::Created,
            power_states: [DomainPowerState::On; 2],
            capabilities: BoundaryCapabilities::SYNC | BoundaryCapabilities::POWER_CONTROL,
        }
    }

    /// Last observed power state for a side.
    pub fn power_state(&self, side: BoundarySideId) -> DomainPowerState {
        self.power_states[side.index()]
    }
}

impl Boundary for DeclarativeBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        self.kind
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
        match self.state {
            BoundaryState::Created | BoundaryState::Quiesced => {
                self.state = BoundaryState::Armed;
                Ok(())
            }
            BoundaryState::Armed => Err(RhetError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            ))),
        }
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        match self.state {
            BoundaryState::Armed => {
                self.state = BoundaryState::Quiesced;
                Ok(())
            }
            _ => Err(RhetError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            ))),
        }
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        Ok(())
    }

    fn power_ops(&mut self) -> Option<&mut dyn BoundaryPowerOps> {
        Some(self)
    }
}

impl BoundaryPowerOps for DeclarativeBoundary {
    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        self.power_states[side.index()] = state;
        Ok(())
    }
}
