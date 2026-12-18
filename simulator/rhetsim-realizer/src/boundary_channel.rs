//! Concrete boundary runtimes (moved from `rhetsim-kit`).
//!
//! The platform owns one of these per manifest boundary: the shared-register
//! [`ChannelBoundary`] with its side views, and the protocol-free
//! [`DeclarativeBoundary`] for boundary kinds whose data plane lives in a
//! component adapter. Boundary contracts (`Boundary` trait and value types)
//! stay in `rhetsim-kit`.

use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::boundary::{
    CHANNEL_DATA_REGS, CHANNEL_ID, CHANNEL_REG_DOORBELL, CHANNEL_REG_ID, CHANNEL_REG_IRQ_ACK,
    CHANNEL_REG_POWER_ACK, CHANNEL_REG_POWER_REQ, CHANNEL_REG_POWER_STATE,
    CHANNEL_REG_POWER_STATUS, CHANNEL_REG_STATUS, CHANNEL_STATUS_IRQ,
};
use rhetsim_kit::{
    encode_power_status, Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind,
    BoundaryPowerCompletion, BoundaryPowerPhase, BoundaryPowerRequest, BoundaryPowerResult,
    BoundaryProbe, BoundarySide, BoundarySideId, BoundaryState, DomainPowerState, PowerAction,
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

fn reset_shared(shared: &Arc<Mutex<ChannelShared>>) -> OmniResult<()> {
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

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn irq_source_descs(&self) -> &[IrqSourceDesc] {
        static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
        DESCS.get_or_init(|| {
            vec![IrqSourceDesc {
                name: "irq".to_string(),
                kind: IrqKind::LevelSensitive,
            }]
        })
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
            let pending_line = lock_shared(&self.shared).set_line(self.side, line);
            if let Some(line) = pending_line {
                line.raise()?;
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        reset_shared(&self.shared)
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

    fn read(&self, offset: u64, _size: MemAccessSize) -> OmniResult<u64> {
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

    fn write(&self, offset: u64, _size: MemAccessSize, value: u64) -> OmniResult<()> {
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
    pub fn build(id: BoundaryId, sides: [BoundarySide; 2]) -> ChannelBuild {
        let shared = Arc::new(Mutex::new(ChannelShared::new()));
        let [side_a, side_b] = sides.clone();
        let view_a: Box<dyn Unit> = Box::new(ChannelView::new(
            side_a.view.clone(),
            BoundarySideId::A,
            side_a.window_size,
            Arc::clone(&shared),
        ));
        let view_b: Box<dyn Unit> = Box::new(ChannelView::new(
            side_b.view.clone(),
            BoundarySideId::B,
            side_b.window_size,
            Arc::clone(&shared),
        ));
        ChannelBuild {
            boundary: Self {
                id,
                sides,
                shared,
                state: BoundaryState::Created,
            },
            views: [view_a, view_b],
        }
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

    fn arm(&mut self) -> OmniResult<()> {
        match self.state {
            BoundaryState::Created | BoundaryState::Quiesced => {
                self.state = BoundaryState::Armed;
                Ok(())
            }
            BoundaryState::Armed => Err(OmniError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            ))),
        }
    }

    fn quiesce(&mut self) -> OmniResult<()> {
        match self.state {
            BoundaryState::Armed => {
                self.state = BoundaryState::Quiesced;
                Ok(())
            }
            _ => Err(OmniError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            ))),
        }
    }

    fn reset(&mut self) -> OmniResult<()> {
        reset_shared(&self.shared)
    }

    fn take_power_requests(&mut self) -> OmniResult<Vec<BoundaryPowerRequest>> {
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

    fn complete_power_request(&mut self, completion: BoundaryPowerCompletion) -> OmniResult<()> {
        lock_shared(&self.shared).power_status[completion.side.index()] = Some(completion);
        Ok(())
    }

    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> OmniResult<()> {
        lock_shared(&self.shared).power_state[side.index()] = state;
        Ok(())
    }

    fn probe(&self, _side: BoundarySideId, probe: &BoundaryProbe) -> OmniResult<u64> {
        match probe {
            BoundaryProbe::DataRegister { index } => {
                let shared = lock_shared(&self.shared);
                shared
                    .data
                    .get(usize::from(*index))
                    .copied()
                    .map(u64::from)
                    .ok_or_else(|| {
                        OmniError::InvalidConfig(format!(
                            "boundary '{}': data register {} is out of range",
                            self.id, index
                        ))
                    })
            }
            BoundaryProbe::ExternalRoundTrips => Err(OmniError::NotSupported(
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

    fn arm(&mut self) -> OmniResult<()> {
        match self.state {
            BoundaryState::Created | BoundaryState::Quiesced => {
                self.state = BoundaryState::Armed;
                Ok(())
            }
            BoundaryState::Armed => Err(OmniError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            ))),
        }
    }

    fn quiesce(&mut self) -> OmniResult<()> {
        match self.state {
            BoundaryState::Armed => {
                self.state = BoundaryState::Quiesced;
                Ok(())
            }
            _ => Err(OmniError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            ))),
        }
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        Ok(())
    }

    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> OmniResult<()> {
        self.power_states[side.index()] = state;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::bus::irq_bus::IrqRouter;
    use rhetsim_core::irq::IrqSink;
    use rhetsim_core::registry::UnitRegistry;
    use rhetsim_core::security::SecurityWorld;
    use rhetsim_kit::{DomainPath, CHANNEL_WINDOW_MIN, CHANNEL_WINDOW_SIZE};

    #[derive(Default)]
    struct RecordingSink {
        raised: Mutex<Vec<u32>>,
        lowered: Mutex<Vec<u32>>,
    }

    impl IrqSink for RecordingSink {
        fn raise(&self, irq_num: u32) -> OmniResult<()> {
            self.raised.lock().expect("raised").push(irq_num);
            Ok(())
        }

        fn lower(&self, irq_num: u32) -> OmniResult<()> {
            self.lowered.lock().expect("lowered").push(irq_num);
            Ok(())
        }

        fn irq_count(&self) -> u32 {
            32
        }
    }

    fn side(id: BoundarySideId, domain: &str, view: &str, irq_sink: Option<&str>) -> BoundarySide {
        BoundarySide {
            id,
            domain: DomainPath::new(domain),
            view: UnitId::new(view),
            window_base: 0,
            window_size: CHANNEL_WINDOW_SIZE,
            irq: irq_sink.map(|_| id.index() as u32 + 1),
            irq_sink: irq_sink.map(UnitId::new),
        }
    }

    type RealizedChannel = (
        ChannelBoundary,
        [Box<dyn Unit>; 2],
        Arc<RecordingSink>,
        Arc<RecordingSink>,
    );

    fn realized() -> RealizedChannel {
        let sink_a = Arc::new(RecordingSink::default());
        let sink_b = Arc::new(RecordingSink::default());
        let line_a: Arc<dyn IrqSink> = sink_a.clone();
        let line_b: Arc<dyn IrqSink> = sink_b.clone();
        let mut router = IrqRouter::new();
        router.register_line(&UnitId::new("mbox0"), "irq", IrqLine::new(line_a, 1));
        router.register_line(&UnitId::new("dpu0.mbox0"), "irq", IrqLine::new(line_b, 2));
        let ChannelBuild {
            mut boundary,
            mut views,
        } = ChannelBoundary::build(
            BoundaryId::new("mbox0"),
            [
                side(BoundarySideId::A, "root", "mbox0", Some("plic0")),
                side(BoundarySideId::B, "dpu0", "dpu0.mbox0", Some("plic1")),
            ],
        );
        let registry = UnitRegistry::new();
        for view in views.iter_mut() {
            let mut ctx = RealizeCtx {
                mem_space: None,
                mem_bus: None,
                hart_id: None,
                dma_ports: None,
                translation_domains: None,
                irq_router: &mut router,
                registry: &registry,
                shared_providers: &[],
                shared_timers: &[],
                world: SecurityWorld::Normal,
            };
            view.realize(&mut ctx).expect("realize view");
        }
        boundary.arm().expect("arm boundary");
        (boundary, views, sink_a, sink_b)
    }

    fn target(view: &dyn Unit) -> &dyn MemTarget {
        view.as_mem_target().expect("view is addressable")
    }

    #[test]
    fn data_registers_are_shared() {
        let (_boundary, views, _, _) = realized();
        target(views[0].as_ref())
            .write(0, MemAccessSize::U32, 0x1234_5678)
            .expect("write data");
        assert_eq!(
            target(views[1].as_ref())
                .read(0, MemAccessSize::U32)
                .expect("read data"),
            0x1234_5678
        );
        target(views[1].as_ref())
            .write(7 * 4, MemAccessSize::U32, 0xfeed)
            .expect("write data 7");
        assert_eq!(
            target(views[0].as_ref())
                .read(7 * 4, MemAccessSize::U32)
                .expect("read data 7"),
            0xfeed
        );
        assert_eq!(
            target(views[0].as_ref())
                .read(CHANNEL_REG_ID, MemAccessSize::U32)
                .expect("read id"),
            CHANNEL_ID as u64
        );
    }

    #[test]
    fn doorbell_raises_peer_irq_and_ack_lowers_it() {
        let (_boundary, views, _root_sink, child_sink) = realized();
        target(views[0].as_ref())
            .write(CHANNEL_REG_DOORBELL, MemAccessSize::U32, 1)
            .expect("doorbell a");
        assert_eq!(*child_sink.raised.lock().expect("raised"), vec![2]);
        assert_eq!(
            target(views[1].as_ref())
                .read(CHANNEL_REG_STATUS, MemAccessSize::U32)
                .expect("status b"),
            CHANNEL_STATUS_IRQ as u64
        );
        target(views[1].as_ref())
            .write(CHANNEL_REG_IRQ_ACK, MemAccessSize::U32, 1)
            .expect("ack b");
        assert_eq!(*child_sink.lowered.lock().expect("lowered"), vec![2]);
        assert_eq!(
            target(views[1].as_ref())
                .read(CHANNEL_REG_STATUS, MemAccessSize::U32)
                .expect("status b"),
            0
        );
        target(views[0].as_ref())
            .write(CHANNEL_REG_DOORBELL, MemAccessSize::U32, 1)
            .expect("doorbell a again");
        assert_eq!(*child_sink.raised.lock().expect("raised"), vec![2, 2]);
    }

    #[test]
    fn bidirectional_doorbells_are_independent() {
        let (_boundary, views, root_sink, child_sink) = realized();
        target(views[1].as_ref())
            .write(CHANNEL_REG_DOORBELL, MemAccessSize::U32, 1)
            .expect("doorbell b");
        assert_eq!(*root_sink.raised.lock().expect("raised"), vec![1]);
        assert!(child_sink.raised.lock().expect("raised").is_empty());
        target(views[0].as_ref())
            .write(CHANNEL_REG_IRQ_ACK, MemAccessSize::U32, 1)
            .expect("ack a");
        assert_eq!(*root_sink.lowered.lock().expect("lowered"), vec![1]);
    }

    #[test]
    fn reset_clears_state_and_lowers_lines() {
        let (mut boundary, views, _root_sink, child_sink) = realized();
        target(views[0].as_ref())
            .write(0, MemAccessSize::U32, 0xdead_beef)
            .expect("write data");
        target(views[0].as_ref())
            .write(CHANNEL_REG_DOORBELL, MemAccessSize::U32, 1)
            .expect("doorbell a");
        boundary.reset().expect("reset");
        assert_eq!(*child_sink.lowered.lock().expect("lowered"), vec![2]);
        assert_eq!(
            target(views[0].as_ref())
                .read(0, MemAccessSize::U32)
                .expect("data"),
            0
        );
        assert_eq!(
            target(views[1].as_ref())
                .read(CHANNEL_REG_STATUS, MemAccessSize::U32)
                .expect("status"),
            0
        );
    }

    #[test]
    fn reset_lowers_pending_irqs_on_both_sides() {
        let (mut boundary, views, root_sink, child_sink) = realized();
        target(views[0].as_ref())
            .write(CHANNEL_REG_DOORBELL, MemAccessSize::U32, 1)
            .expect("doorbell a");
        target(views[1].as_ref())
            .write(CHANNEL_REG_DOORBELL, MemAccessSize::U32, 1)
            .expect("doorbell b");
        assert_eq!(*root_sink.raised.lock().expect("raised"), vec![1]);
        assert_eq!(*child_sink.raised.lock().expect("raised"), vec![2]);

        boundary.reset().expect("reset");
        assert_eq!(*root_sink.lowered.lock().expect("lowered"), vec![1]);
        assert_eq!(*child_sink.lowered.lock().expect("lowered"), vec![2]);
        assert_eq!(boundary.state(), BoundaryState::Armed);
        for view in &views {
            assert_eq!(
                target(view.as_ref())
                    .read(0, MemAccessSize::U32)
                    .expect("data"),
                0
            );
            assert_eq!(
                target(view.as_ref())
                    .read(CHANNEL_REG_STATUS, MemAccessSize::U32)
                    .expect("status"),
                0
            );
        }
    }

    #[test]
    fn power_register_offsets_fit_the_minimum_window() {
        assert_eq!(CHANNEL_REG_POWER_STATE + 4, CHANNEL_WINDOW_MIN);
        assert_eq!(CHANNEL_REG_POWER_STATE, CHANNEL_REG_POWER_ACK + 4);
    }

    #[test]
    fn power_request_round_trips_through_the_side_queue() {
        let (mut boundary, views, _, _) = realized();
        let side_a = target(views[0].as_ref());
        let side_b = target(views[1].as_ref());

        side_a
            .write(CHANNEL_REG_POWER_REQ, MemAccessSize::U32, 0x501)
            .expect("queue off");
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("pending status"),
            encode_power_status(BoundaryPowerPhase::Pending, BoundaryPowerResult::Ok, 1, 5) as u64
        );
        assert_eq!(
            side_b
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("peer status"),
            0
        );

        let requests = boundary.take_power_requests().expect("drain");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].boundary.as_str(), "mbox0");
        assert_eq!(requests[0].side, BoundarySideId::A);
        assert_eq!(requests[0].action, PowerAction::Off);
        assert_eq!(requests[0].sequence, 5);

        boundary
            .complete_power_request(BoundaryPowerCompletion {
                side: BoundarySideId::A,
                action_code: 1,
                sequence: 5,
                result: BoundaryPowerResult::Ok,
            })
            .expect("complete");
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("done status"),
            encode_power_status(BoundaryPowerPhase::Done, BoundaryPowerResult::Ok, 1, 5) as u64
        );
        side_a
            .write(CHANNEL_REG_POWER_ACK, MemAccessSize::U32, 1)
            .expect("ack");
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("idle status"),
            0
        );

        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATE, MemAccessSize::U32)
                .expect("initial state"),
            DomainPowerState::On.code() as u64
        );
        boundary
            .set_power_state(BoundarySideId::A, DomainPowerState::Off)
            .expect("publish state");
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATE, MemAccessSize::U32)
                .expect("off state"),
            DomainPowerState::Off.code() as u64
        );
        assert_eq!(
            side_b
                .read(CHANNEL_REG_POWER_STATE, MemAccessSize::U32)
                .expect("peer state"),
            DomainPowerState::On.code() as u64
        );
    }

    #[test]
    fn duplicate_request_reports_busy_and_keeps_the_first() {
        let (mut boundary, views, _, _) = realized();
        let side_a = target(views[0].as_ref());
        side_a
            .write(CHANNEL_REG_POWER_REQ, MemAccessSize::U32, 0x101)
            .expect("first request");
        side_a
            .write(CHANNEL_REG_POWER_REQ, MemAccessSize::U32, 0x204)
            .expect("second request");
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("busy status"),
            encode_power_status(BoundaryPowerPhase::Done, BoundaryPowerResult::Busy, 4, 2) as u64
        );
        let requests = boundary.take_power_requests().expect("drain");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].action, PowerAction::Off);
        assert_eq!(requests[0].sequence, 1);
    }

    #[test]
    fn invalid_action_reports_not_supported() {
        let (mut boundary, views, _, _) = realized();
        let side_a = target(views[0].as_ref());
        side_a
            .write(CHANNEL_REG_POWER_REQ, MemAccessSize::U32, 0x305)
            .expect("invalid request");
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("invalid status"),
            encode_power_status(
                BoundaryPowerPhase::Done,
                BoundaryPowerResult::NotSupported,
                5,
                3
            ) as u64
        );
        assert!(boundary.take_power_requests().expect("drain").is_empty());
    }

    #[test]
    fn channel_reset_clears_power_queues_and_state() {
        let (mut boundary, views, _, _) = realized();
        let side_a = target(views[0].as_ref());
        side_a
            .write(CHANNEL_REG_POWER_REQ, MemAccessSize::U32, 0x201)
            .expect("queue request");
        boundary
            .set_power_state(BoundarySideId::A, DomainPowerState::Off)
            .expect("publish off");
        boundary.reset().expect("reset");
        assert!(boundary.take_power_requests().expect("drain").is_empty());
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATUS, MemAccessSize::U32)
                .expect("status"),
            0
        );
        assert_eq!(
            side_a
                .read(CHANNEL_REG_POWER_STATE, MemAccessSize::U32)
                .expect("state"),
            DomainPowerState::On.code() as u64
        );
    }

    #[test]
    fn lifecycle_transitions_are_enforced() {
        let ChannelBuild {
            mut boundary,
            views: _,
        } = ChannelBoundary::build(
            BoundaryId::new("mbox0"),
            [
                side(BoundarySideId::A, "root", "mbox0", None),
                side(BoundarySideId::B, "dpu0", "dpu0.mbox0", None),
            ],
        );
        assert_eq!(boundary.state(), BoundaryState::Created);
        assert!(boundary.quiesce().is_err());
        boundary.arm().expect("arm");
        assert_eq!(boundary.state(), BoundaryState::Armed);
        assert!(boundary.arm().is_err());
        boundary.quiesce().expect("quiesce");
        assert_eq!(boundary.state(), BoundaryState::Quiesced);
        boundary.reset().expect("reset quiesced");
        boundary.arm().expect("re-arm");
        assert_eq!(boundary.kind(), BoundaryKind::Channel);
        assert_eq!(boundary.id().as_str(), "mbox0");
        assert_eq!(boundary.sides()[0].view.as_str(), "mbox0");
        assert_eq!(boundary.sides()[1].view.as_str(), "dpu0.mbox0");
    }

    #[test]
    fn pcie_function_capabilities_and_lifecycle() {
        let mut boundary = DeclarativeBoundary::new(
            BoundaryKind::PcieFunction,
            BoundaryId::new("dpu-pf"),
            [
                side(BoundarySideId::A, "root", "cpu0", None),
                side(BoundarySideId::B, "dpu0", "dpu0.soc0", None),
            ],
        );
        assert_eq!(boundary.kind(), BoundaryKind::PcieFunction);
        assert_eq!(boundary.kind().name(), "pcie_function");
        let caps = boundary.capabilities();
        assert!(caps.contains(BoundaryCapabilities::FUNCTION_RESET));
        assert!(caps.contains(BoundaryCapabilities::DECLARATIVE_PATH));
        assert!(caps.contains(BoundaryCapabilities::SYNC));
        assert!(caps.contains(BoundaryCapabilities::POWER_CONTROL));
        assert!(!caps.contains(BoundaryCapabilities::ADDRESS_WINDOW));
        assert!(!caps.contains(BoundaryCapabilities::IRQ_ROUTE));
        assert!(!caps.contains(BoundaryCapabilities::DMA_PORT));
        assert!(!caps.contains(BoundaryCapabilities::SHARED_STATE));

        assert_eq!(boundary.state(), BoundaryState::Created);
        boundary.arm().expect("arm");
        boundary
            .set_power_state(BoundarySideId::B, DomainPowerState::Suspended)
            .expect("power state");
        assert_eq!(
            boundary.power_state(BoundarySideId::B),
            DomainPowerState::Suspended
        );
        boundary.quiesce().expect("quiesce");
        boundary.reset().expect("reset");
        assert_eq!(
            boundary.power_state(BoundarySideId::B),
            DomainPowerState::On
        );
        assert_eq!(boundary.state(), BoundaryState::Created);
    }

    #[test]
    fn declarative_channel_models_sync_and_power_only() {
        let mut boundary = DeclarativeBoundary::declarative_channel(
            BoundaryId::new("ipcm0"),
            [
                side(BoundarySideId::A, "little", "ipcm0", None),
                side(BoundarySideId::B, "big", "ipcm0", None),
            ],
        );
        assert_eq!(boundary.kind(), BoundaryKind::Channel);
        let caps = boundary.capabilities();
        assert!(caps.contains(BoundaryCapabilities::SYNC));
        assert!(caps.contains(BoundaryCapabilities::POWER_CONTROL));
        assert!(!caps.contains(BoundaryCapabilities::ADDRESS_WINDOW));
        assert!(!caps.contains(BoundaryCapabilities::IRQ_ROUTE));
        assert!(!caps.contains(BoundaryCapabilities::SHARED_STATE));
        assert!(!caps.contains(BoundaryCapabilities::DMA_PORT));

        boundary.arm().expect("arm");
        boundary
            .set_power_state(BoundarySideId::B, DomainPowerState::Off)
            .expect("power state");
        assert_eq!(
            boundary.power_state(BoundarySideId::B),
            DomainPowerState::Off
        );
        boundary.reset().expect("reset");
        assert_eq!(boundary.state(), BoundaryState::Created);
    }
}
