use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::IrqLine;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::RealizeCtx;
use rhetsim_core::unit::Unit;
use rhetsim_core::unit::UnitId;
use rhetsim_kit::boundary::CHANNEL_ID;
use rhetsim_kit::boundary::CHANNEL_REG_DOORBELL;
use rhetsim_kit::boundary::CHANNEL_REG_ID;
use rhetsim_kit::boundary::CHANNEL_REG_IRQ_ACK;
use rhetsim_kit::boundary::CHANNEL_REG_POWER_ACK;
use rhetsim_kit::boundary::CHANNEL_REG_POWER_REQ;
use rhetsim_kit::boundary::CHANNEL_REG_POWER_STATE;
use rhetsim_kit::boundary::CHANNEL_REG_POWER_STATUS;
use rhetsim_kit::boundary::CHANNEL_REG_STATUS;
use rhetsim_kit::boundary::CHANNEL_STATUS_IRQ;
use rhetsim_kit::encode_power_status;
use rhetsim_kit::Boundary;
use rhetsim_kit::BoundaryCapabilities;
use rhetsim_kit::BoundaryId;
use rhetsim_kit::BoundaryKind;
use rhetsim_kit::BoundaryPowerCompletion;
use rhetsim_kit::BoundaryPowerPhase;
use rhetsim_kit::BoundaryPowerResult;
use rhetsim_kit::BoundarySide;
use rhetsim_kit::BoundarySideId;
use rhetsim_kit::BoundaryState;
use rhetsim_kit::DomainPowerState;
use rhetsim_kit::PowerAction;
use rhetsim_kit::{DomainPath, CHANNEL_WINDOW_MIN, CHANNEL_WINDOW_SIZE};
use rhetsim_realizer::boundary_channel::*;
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Default)]
struct RecordingSink {
    raised: Mutex<Vec<u32>>,
    lowered: Mutex<Vec<u32>>,
}

impl IrqSink for RecordingSink {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.raised.lock().expect("raised").push(irq_num);
        Ok(())
    }

    fn lower(&self, irq_num: u32) -> RhetResult<()> {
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
        view: Some(UnitId::new(view)),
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
    )
    .expect("channel build");
    let registry = UnitRegistry::new();
    for view in views.iter_mut() {
        let mut ctx = RealizeCtx {
            mem_bus: None,
            hart_id: None,
            initiator_id: 0,
            dma_ports: None,
            translation_domains: None,
            irq_domains: None,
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
    view.capability::<rhetsim_kit::unit::MemTargetCapability>()
        .expect("view is addressable")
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
    )
    .expect("channel build");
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
    assert_eq!(
        boundary.sides()[0].view.as_ref().map(|view| view.as_str()),
        Some("mbox0")
    );
    assert_eq!(
        boundary.sides()[1].view.as_ref().map(|view| view.as_str()),
        Some("dpu0.mbox0")
    );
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
    // Declarative PCIe function has no guest power mailbox: platform-side
    // power state publication is supported, guest completion is explicit
    // NotSupported, and the default request drain is empty.
    assert!(boundary.take_power_requests().expect("drain").is_empty());
    let unsupported = boundary
        .complete_power_request(BoundaryPowerCompletion {
            side: BoundarySideId::A,
            action_code: 1,
            sequence: 1,
            result: BoundaryPowerResult::NotSupported,
        })
        .expect_err("pcie_function has no guest power mailbox");
    assert!(
        matches!(unsupported, RhetError::NotSupported(_)),
        "{unsupported}"
    );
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

#[test]
fn channel_capability_accessors_match_declared_ops() {
    let (mut boundary, _views, _sink_a, _sink_b) = realized();
    assert!(boundary.power_ops().is_some());
    assert!(boundary.probe_ops().is_some());
    assert!(boundary.qos_ops().is_none());
    assert!(boundary.security_ops().is_none());
    assert!(boundary.function_reset_ops().is_none());
    assert!(boundary.take_power_requests().expect("drain").is_empty());
}
