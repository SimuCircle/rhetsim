use rhetsim_core::error::RhetResult;
use rhetsim_core::iommu::TranslationState;
use rhetsim_core::iommu::{DomainId, IommuAccess, IommuPerms};
use rhetsim_core::irq::IrqLine;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::irq::{MsiDesc, MsiSender, MSI_ADDR_BASE};
use rhetsim_core::qos::{QosArbitration, QosProfile, QosRequest};
use rhetsim_core::security::MemSecurity;
use rhetsim_kit::Boundary;
use rhetsim_kit::BoundaryCapabilities;
use rhetsim_kit::BoundaryId;
use rhetsim_kit::BoundaryKind;
use rhetsim_kit::BoundarySide;
use rhetsim_kit::BoundarySideId;
use rhetsim_kit::BoundaryState;
use rhetsim_kit::{BoundaryProbe, DomainPath};
use rhetsim_realizer::boundary_channel::{ChannelBoundary, DeclarativeBoundary};
use rhetsim_realizer::boundary_ext::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

fn side(id: BoundarySideId, domain: &str, view: &str) -> BoundarySide {
    BoundarySide {
        id,
        domain: DomainPath::new(domain),
        view: rhetsim_core::unit::UnitId::new(view),
        window_base: 0,
        window_size: 0x1000,
        irq: None,
        irq_sink: None,
    }
}

fn sides() -> [BoundarySide; 2] {
    [
        side(BoundarySideId::A, "root", "a0"),
        side(BoundarySideId::B, "child", "b0"),
    ]
}

struct Sink {
    raises: AtomicU32,
    pulses: std::sync::Mutex<Vec<u32>>,
}

impl Sink {
    fn new() -> Self {
        Self {
            raises: AtomicU32::new(0),
            pulses: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn pulse_count(&self) -> usize {
        self.pulses.lock().unwrap().len()
    }

    fn pulsed(&self) -> Vec<u32> {
        self.pulses.lock().unwrap().clone()
    }
}

impl IrqSink for Sink {
    fn raise(&self, _irq_num: u32) -> RhetResult<()> {
        self.raises.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        Ok(())
    }
    fn pulse(&self, irq_num: u32) -> RhetResult<()> {
        self.pulses.lock().unwrap().push(irq_num);
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        64
    }
}

#[test]
fn new_kinds_advertise_their_capabilities() {
    assert_eq!(BoundaryKind::FabricPort.name(), "fabric_port");
    assert!(BoundaryKind::FabricPort
        .capabilities()
        .contains(BoundaryCapabilities::FABRIC_WINDOW));
    assert!(BoundaryKind::TranslationDomain
        .capabilities()
        .contains(BoundaryCapabilities::TRANSLATION));
    assert!(BoundaryKind::IrqDomain
        .capabilities()
        .contains(BoundaryCapabilities::IRQ_REMAP));
    assert!(BoundaryKind::SecurityDomain
        .capabilities()
        .contains(BoundaryCapabilities::SECURITY));
    let pcie = BoundaryKind::PcieFunction.capabilities();
    assert!(pcie.contains(BoundaryCapabilities::FUNCTION_RESET));
    assert!(pcie.contains(BoundaryCapabilities::DECLARATIVE_PATH));
    assert!(!pcie.contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(!pcie.contains(BoundaryCapabilities::DMA_PORT));
}

fn plain_boundary_has_no_timed_qos() -> bool {
    let plain = FabricPortBoundary::new(BoundaryId::new("plain"), sides(), Vec::new());
    plain.timed_qos().is_none()
}

#[test]
fn fabric_port_qos_plans_latency_bandwidth_and_priority() {
    let profile = QosProfile::new(8, 120, 2, QosArbitration::StrictPriority);
    let boundary = FabricPortBoundary::new(
        BoundaryId::new("noc0"),
        sides(),
        vec![FabricRoute {
            side: BoundarySideId::A,
            base: 0x1000,
            size: 0x1000,
            target_base: 0x8000,
        }],
    )
    .with_qos(profile);
    assert!(boundary.capabilities().contains(BoundaryCapabilities::QOS));
    assert_eq!(boundary.qos_profile(), Some(profile));
    assert!(boundary.qos_model().is_some());
    // The runtime timed adapter is exposed through the Boundary trait so
    // entry timing can drain deterministic completions.
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let adapter = boundary.timed_qos().expect("timed adapter").clone();
    adapter.submit(64, 0).expect("submit");
    adapter.advance_ns(128).expect("advance");
    assert_eq!(adapter.take_events(), 1);
    assert_eq!(adapter.drain_completions()[0].ready_ns, 128);
    // Trait default: non-fabric boundaries expose no adapter.
    assert!(plain_boundary_has_no_timed_qos());
    let completions = boundary
        .qos_plan(&[
            QosRequest::new(1, 64, 0),
            QosRequest::new(2, 64, 1),
            QosRequest::new(3, 64, 2).priority(5),
        ])
        .expect("qos plan");
    let ids: Vec<u64> = completions.iter().map(|completion| completion.id).collect();
    assert_eq!(ids, vec![1, 3, 2]);
    assert_eq!(completions[0].ready_ns, 128);
    assert_eq!(completions[1].start_ns, 128);
    assert_eq!(completions[1].ready_ns, 256);
    assert_eq!(completions[2].start_ns, 256);
    assert_eq!(completions[2].ready_ns, 384);

    let plain = FabricPortBoundary::new(BoundaryId::new("noc1"), sides(), Vec::new());
    assert!(!plain.capabilities().contains(BoundaryCapabilities::QOS));
    assert!(plain.qos_profile().is_none());
    assert!(plain.qos_plan(&[]).is_err());
}

#[test]
fn translation_state_maps_and_resets_per_stream() {
    let state = TranslationState::new();
    state.attach(0x100, DomainId(1)).expect("attach");
    state
        .map(0x100, 0x1000, 0x2000, 0x8000_0000, IommuPerms::rw())
        .expect("map");
    assert_eq!(
        state
            .translate(0x100, 0x1800, 4, IommuAccess::Read)
            .expect("translate"),
        0x8000_0800
    );
    state
        .map(0x100, 0x3000, 0x4000, 0x9000_0000, IommuPerms::ro())
        .expect("map ro");
    assert!(state
        .translate(0x100, 0x3000, 4, IommuAccess::Write)
        .is_err());
    state.reset_stream(0x100);
    assert!(state
        .translate(0x100, 0x1800, 4, IommuAccess::Read)
        .is_err());
}

#[test]
fn irq_domain_routes_and_resets_per_stream() {
    let state = Arc::new(IrqDomainState::new(8192, 32));
    let sink = Arc::new(Sink::new());
    // The route pulses the target sink at the routed INTID, regardless of
    // the line's own stored number.
    let line = IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 40);
    state
        .program(
            7,
            3,
            8195,
            MsiDesc {
                addr: MSI_ADDR_BASE,
                data: 8195,
                vector: 3,
            },
            Some(line),
        )
        .expect("program");
    assert_eq!(state.deliver(7, 3).expect("deliver"), 8195);
    assert_eq!(sink.pulsed(), vec![8195]);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 0);

    // MSI delivery validates the address window and data == routed INTID.
    let valid = MsiDesc {
        addr: MSI_ADDR_BASE,
        data: 8195,
        vector: 3,
    };
    assert_eq!(state.deliver_msi(7, &valid).expect("deliver msi"), 8195);
    assert!(state
        .deliver_msi(
            7,
            &MsiDesc {
                addr: 0x1000,
                data: 8195,
                vector: 3,
            },
        )
        .is_err());
    assert!(state
        .deliver_msi(
            7,
            &MsiDesc {
                addr: MSI_ADDR_BASE,
                data: 8196,
                vector: 3,
            },
        )
        .is_err());
    assert_eq!(sink.pulsed(), vec![8195, 8195]);

    // A route without an irq_sink target is a hard error, not a silent drop.
    state
        .program(
            8,
            0,
            8196,
            MsiDesc {
                addr: MSI_ADDR_BASE,
                data: 8196,
                vector: 0,
            },
            None,
        )
        .expect("program unwired");
    let error = state.deliver(8, 0).expect_err("unwired route");
    assert!(error.to_string().contains("no irq_sink"), "{error}");

    // RemapMsiSender drives the routed sink with the remapped INTID.
    let sender = RemapMsiSender::new(Arc::clone(&state), 7);
    sender.send_msi(&valid).expect("RemapMsiSender deliver");
    assert_eq!(sink.pulsed(), vec![8195, 8195, 8195]);
    let _ = sender;
    state.reset_stream(7);
    assert!(state.deliver(7, 3).is_err());
    assert!(state.deliver_msi(7, &valid).is_err());
}

#[test]
fn security_boundary_checks_side_worlds() {
    let boundary = SecurityBoundary::new(
        BoundaryId::new("sec0"),
        sides(),
        [MemSecurity::Secure, MemSecurity::NonSecure],
    );
    assert!(boundary
        .check(BoundarySideId::A, MemSecurity::Secure)
        .is_ok());
    assert!(boundary
        .check(BoundarySideId::A, MemSecurity::NonSecure)
        .is_ok());
    assert!(boundary
        .check(BoundarySideId::B, MemSecurity::Secure)
        .is_err());
    assert!(boundary
        .check(BoundarySideId::B, MemSecurity::NonSecure)
        .is_ok());
}

#[test]
fn pcie_function_reset_invalidates_only_the_function_stream() {
    let translation = Arc::new(TranslationState::new());
    translation.attach(0x100, DomainId(1)).expect("attach");
    translation.attach(0x200, DomainId(2)).expect("attach");
    translation
        .map(0x100, 0x0, 0x1000, 0x8000_0000, IommuPerms::rw())
        .expect("map 100");
    translation
        .map(0x200, 0x0, 0x1000, 0x9000_0000, IommuPerms::rw())
        .expect("map 200");
    let irq = Arc::new(IrqDomainState::new(0, 8));
    let sink = Arc::new(Sink::new());
    for stream in [0x100, 0x200] {
        let intid = stream & 0x7;
        irq.program(
            stream,
            0,
            intid,
            MsiDesc {
                addr: MSI_ADDR_BASE,
                data: intid,
                vector: 0,
            },
            Some(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, intid)),
        )
        .expect("program IRQ route");
    }
    let routing = Arc::new(PcieFunctionRouting::new(
        Some(Arc::clone(&translation)),
        Some(Arc::clone(&irq)),
        0x100,
    ));
    let sender = routing.msi_sender().expect("irq domain sender");
    let desc = MsiDesc {
        addr: MSI_ADDR_BASE,
        data: 0x100 & 0x7,
        vector: 0,
    };
    sender.send_msi(&desc).expect("deliver before FLR");
    assert_eq!(sink.pulse_count(), 1);
    let mut boundary = PcieFunctionBoundary::new(BoundaryId::new("pf0"), sides(), routing.clone());
    boundary.reset_function(BoundarySideId::A).expect("flr");
    assert!(translation
        .translate(0x100, 0, 4, IommuAccess::Read)
        .is_err());
    assert!(translation
        .translate(0x200, 0, 4, IommuAccess::Read)
        .is_ok());
    assert!(irq.deliver(0x100, 0).is_err(), "function vector removed");
    assert!(
        sender.send_msi(&desc).is_err(),
        "FLR removed function route"
    );
    assert!(irq.deliver(0x200, 0).is_ok(), "peer stream survives");
    assert_eq!(routing.epoch(), 1);
}

fn test_double_external_boundary() -> ExternalDomainBoundary {
    let config = rhetsim_external::ExternalConnectConfig {
        adapter: "test_double".into(),
        endpoint: Some("inproc".into()),
        command: None,
        timeout: std::time::Duration::from_millis(5000),
    };
    let hello = rhetsim_external::ExternalHelloRequest {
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
    let caps = BoundaryKind::ExternalDomain.capabilities()
        | BoundaryCapabilities::ADDRESS_WINDOW
        | BoundaryCapabilities::IRQ_ROUTE
        | BoundaryCapabilities::DMA_PORT;
    ExternalDomainBoundary::new(BoundaryId::new("ext0"), sides(), caps, config, hello)
}

#[test]
fn external_domain_boundary_handshake_and_lifecycle() {
    assert_eq!(
        BoundaryKind::ExternalDomain.capabilities(),
        BoundaryCapabilities::SYNC
    );
    let mut boundary = test_double_external_boundary();
    assert_eq!(boundary.kind(), BoundaryKind::ExternalDomain);
    assert_eq!(boundary.kind().name(), "external_domain");
    assert_eq!(boundary.transport_name(), "test_double");
    assert!(boundary
        .capabilities()
        .contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(boundary
        .capabilities()
        .contains(BoundaryCapabilities::IRQ_ROUTE));
    assert!(!boundary
        .capabilities()
        .contains(BoundaryCapabilities::DECLARATIVE_PATH));
    assert!(boundary
        .capabilities()
        .contains(BoundaryCapabilities::DMA_PORT));
    assert_eq!(boundary.epoch(), 0);
    boundary.arm().expect("arm");
    assert_eq!(boundary.state(), BoundaryState::Armed);
    assert_eq!(boundary.roundtrips(), 1);
    assert!(boundary.arm().is_err(), "double arm is rejected");
    boundary.quiesce().expect("quiesce");
    assert_eq!(boundary.state(), BoundaryState::Quiesced);
    assert_eq!(boundary.roundtrips(), 2);
    boundary.arm().expect("re-arm");
    assert_eq!(boundary.roundtrips(), 3);
    assert_eq!(
        boundary
            .probe(BoundarySideId::A, &BoundaryProbe::ExternalRoundTrips)
            .expect("probe"),
        3
    );
    boundary.reset().expect("reset");
    assert_eq!(boundary.state(), BoundaryState::Created);
    assert_eq!(boundary.epoch(), 1);
    assert_eq!(boundary.roundtrips(), 4);
    boundary.arm().expect("re-arm after reset");
    assert_eq!(boundary.epoch(), 1);
    assert_eq!(boundary.roundtrips(), 5);
    boundary.shutdown().expect("shutdown");
    assert_eq!(boundary.state(), BoundaryState::Created);
    assert_eq!(boundary.roundtrips(), 0);
}

#[test]
fn cxl_and_chiplet_capabilities_follow_declarations() {
    assert_eq!(BoundaryKind::Cxl.name(), "cxl");
    assert_eq!(BoundaryKind::Chiplet.name(), "chiplet");
    let cxl = BoundaryKind::Cxl.capabilities() | BoundaryCapabilities::COHERENCY;
    assert!(cxl.contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(cxl.contains(BoundaryCapabilities::COHERENCY));
    let chiplet = BoundaryKind::Chiplet.capabilities()
        | BoundaryCapabilities::COHERENCY
        | BoundaryCapabilities::QOS;
    assert!(chiplet.contains(BoundaryCapabilities::FABRIC_WINDOW));
    assert!(chiplet.contains(BoundaryCapabilities::COHERENCY));
    let mut decl =
        DeclarativeBoundary::new(BoundaryKind::Chiplet, BoundaryId::new("d2d0"), sides())
            .with_capabilities(chiplet);
    assert_eq!(decl.kind(), BoundaryKind::Chiplet);
    assert!(decl.capabilities().contains(BoundaryCapabilities::QOS));
    decl.arm().expect("arm");
    decl.quiesce().expect("quiesce");
}

#[test]
fn channel_probe_reads_shared_data() {
    let build = ChannelBoundary::build(BoundaryId::new("mhu0"), sides());
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    // The shared data register is written by the view; probing it here
    // exercises the boundary-owned observation path.
    assert_eq!(
        boundary
            .probe(BoundarySideId::A, &BoundaryProbe::DataRegister { index: 0 })
            .expect("probe"),
        0
    );
    assert!(boundary
        .probe(BoundarySideId::A, &BoundaryProbe::DataRegister { index: 9 })
        .is_err());
}

#[test]
fn fabric_port_qos_carries_traffic_class_into_runtime_adapter() {
    let profile = QosProfile::new(8, 120, 2, QosArbitration::StrictPriority);
    let boundary = FabricPortBoundary::new(BoundaryId::new("noc-class"), sides(), Vec::new())
        .with_qos_class(profile, Some("best-effort".to_string()));
    assert_eq!(boundary.qos_class(), Some("best-effort"));
    let adapter = boundary.timed_qos().expect("timed adapter");
    assert_eq!(adapter.traffic_class(), Some("best-effort"));
    assert_eq!(adapter.profile(), profile);
    // The query model and runtime adapter share the same profile/model.
    let planned = boundary
        .qos_plan(&[QosRequest::new(1, 64, 0)])
        .expect("qos plan");
    assert_eq!(planned[0].ready_ns, 128);
    assert!(boundary.qos_model().is_some());
}

#[test]
fn static_irq_route_survives_function_reset_while_dynamic_route_is_cleared() {
    let state = Arc::new(IrqDomainState::new(0, 8));
    let sink = Arc::new(Sink::new());
    let desc = MsiDesc {
        addr: MSI_ADDR_BASE,
        data: 3,
        vector: 1,
    };
    state
        .program_static(
            7,
            1,
            3,
            desc,
            Some(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 3)),
        )
        .expect("program static");
    state
        .program(
            7,
            2,
            4,
            MsiDesc {
                addr: MSI_ADDR_BASE,
                data: 4,
                vector: 2,
            },
            Some(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 4)),
        )
        .expect("program dynamic");

    state.reset_stream(7);
    assert_eq!(state.deliver(7, 1).expect("static route kept"), 3);
    assert_eq!(state.deliver_msi(7, &desc).expect("static msi kept"), 3);
    assert!(state.deliver(7, 2).is_err(), "dynamic route cleared");
    assert_eq!(sink.pulsed(), vec![3, 3]);
    state.clear();
    assert!(state.deliver(7, 1).is_err());
}
