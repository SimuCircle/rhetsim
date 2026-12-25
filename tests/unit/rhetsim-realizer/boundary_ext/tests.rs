use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::iommu::TranslationState;
use rhetsim_core::iommu::{DomainId, IommuAccess, IommuPerms};
use rhetsim_core::irq::IrqLine;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::irq::{MsiDesc, MsiSender, MSI_ADDR_BASE};
use rhetsim_core::mem::{validate_access_size, AtomicOp, MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::qos::{QosArbitration, QosProfile, QosRequest};
use rhetsim_core::security::{MemSecurity, SecurityWorld};
use rhetsim_core::time::Timeline;
use rhetsim_core::unit::UnitId;
use rhetsim_external::{
    ExternalConnectConfig, ExternalHelloRequest, ExternalIrqDesc, IrqKind, ResponseStatus,
    TestDoubleConfig, TestDoubleEvent, TestDoubleLocalMemOp, WindowDesc, WindowSide,
};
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
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn side(id: BoundarySideId, domain: &str, view: &str) -> BoundarySide {
    BoundarySide {
        id,
        domain: DomainPath::new(domain),
        view: Some(rhetsim_core::unit::UnitId::new(view)),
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
    lowers: AtomicU32,
    pulses: std::sync::Mutex<Vec<u32>>,
}

impl Sink {
    fn new() -> Self {
        Self {
            raises: AtomicU32::new(0),
            lowers: AtomicU32::new(0),
            pulses: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn raise_count(&self) -> u32 {
        self.raises.load(Ordering::SeqCst)
    }

    fn lower_count(&self) -> u32 {
        self.lowers.load(Ordering::SeqCst)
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
        self.lowers.fetch_add(1, Ordering::SeqCst);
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
    assert!(boundary.qos_ops().is_some());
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
    assert!(plain.qos_ops().is_none());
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
        test_double: Default::default(),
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
    assert_eq!(boundary.epoch(), 1, "quiesce re-arm starts a new epoch");
    assert_eq!(
        boundary
            .probe(BoundarySideId::A, &BoundaryProbe::ExternalRoundTrips)
            .expect("probe"),
        3
    );
    boundary.reset().expect("reset");
    assert_eq!(boundary.state(), BoundaryState::Created);
    assert_eq!(boundary.epoch(), 2);
    assert_eq!(boundary.roundtrips(), 4);
    boundary.arm().expect("re-arm after reset");
    assert_eq!(boundary.epoch(), 2);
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
    let build = ChannelBoundary::build(BoundaryId::new("mhu0"), sides()).expect("channel build");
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

struct LocalRam {
    data: Mutex<Vec<u8>>,
}

impl LocalRam {
    fn new(size: usize) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(vec![0u8; size]),
        })
    }
}

impl MemTarget for LocalRam {
    fn target_id(&self) -> u32 {
        1
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.data.lock().unwrap().len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        let mut buf = [0u8; 8];
        self.read_bulk(offset, &mut buf[..size as usize])?;
        Ok(u64::from_le_bytes(buf))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        validate_access_size(size)?;
        let bytes = val.to_le_bytes();
        self.write_bulk(offset, &bytes[..size as usize])
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let data = self.data.lock().unwrap();
        let start = usize::try_from(offset).map_err(|_| RhetError::AddressNotMapped(offset))?;
        let end = start
            .checked_add(buf.len())
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > data.len() {
            return Err(RhetError::AddressNotMapped(offset));
        }
        buf.copy_from_slice(&data[start..end]);
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        let mut data = self.data.lock().unwrap();
        let start = usize::try_from(offset).map_err(|_| RhetError::AddressNotMapped(offset))?;
        let end = start
            .checked_add(buf.len())
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > data.len() {
            return Err(RhetError::AddressNotMapped(offset));
        }
        data[start..end].copy_from_slice(buf);
        Ok(())
    }
}

fn local_bus(ram: &Arc<LocalRam>, base: u64) -> Arc<MemBus> {
    let mut bus = MemBus::new("root-sys");
    let target: Arc<dyn MemTarget> = ram.clone();
    bus.map(target, base, MemAttrs::rw(), None)
        .expect("map ram");
    Arc::new(bus)
}

fn external_config(config: TestDoubleConfig) -> ExternalConnectConfig {
    ExternalConnectConfig {
        adapter: "test_double".into(),
        endpoint: Some("inproc".into()),
        command: None,
        timeout: Duration::from_millis(5000),
        test_double: config,
    }
}

fn external_hello(windows: Vec<WindowDesc>, irqs: Vec<ExternalIrqDesc>) -> ExternalHelloRequest {
    ExternalHelloRequest {
        op: "hello".into(),
        time_ns: 0,
        protocol_version: 1,
        boundary_id: "ext0".into(),
        adapter: "test_double".into(),
        capabilities: vec!["sync".into(), "address_window".into(), "irq_route".into()],
        windows,
        irqs,
        epoch: 0,
        event_results: Vec::new(),
    }
}

fn external_window(
    id: u32,
    side: WindowSide,
    base: u64,
    size: u64,
    target_base: u64,
) -> WindowDesc {
    WindowDesc {
        id,
        side,
        base,
        size,
        target_base,
    }
}

fn external_caps() -> BoundaryCapabilities {
    BoundaryKind::ExternalDomain.capabilities()
        | BoundaryCapabilities::ADDRESS_WINDOW
        | BoundaryCapabilities::IRQ_ROUTE
}

fn build_external(
    windows: Vec<WindowDesc>,
    irqs: Vec<ExternalIrqDesc>,
    config: TestDoubleConfig,
    views: Vec<(UnitId, u32)>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> ExternalDomainBuild {
    ExternalDomainBoundary::build(
        BoundaryId::new("ext0"),
        sides(),
        external_caps(),
        external_config(config),
        external_hello(windows, irqs),
        views,
        timeline,
    )
    .expect("build external boundary")
}

fn irq_desc(id: &str, line: u32, kind: IrqKind) -> ExternalIrqDesc {
    ExternalIrqDesc {
        id: id.into(),
        line,
        kind,
    }
}

#[test]
fn external_window_data_plane_and_bulk_writes() {
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x50000, 0x200000)],
        Vec::new(),
        TestDoubleConfig::new(),
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    let view = &build.window_views[0];
    assert_eq!(view.size(), 0x50000);
    view.write(0x10, MemAccessSize::U32, 0x1234_5678)
        .expect("write");
    assert_eq!(
        view.read(0x10, MemAccessSize::U32).expect("read"),
        0x1234_5678
    );
    view.write(0x20, MemAccessSize::U64, 100)
        .expect("init atomic");
    let old = view
        .atomic_rmw(0x20, MemAccessSize::U64, AtomicOp::Add, 23)
        .expect("atomic add");
    assert_eq!(old, 100);
    assert_eq!(
        view.read(0x20, MemAccessSize::U64).expect("read after add"),
        123
    );
    let old = view
        .atomic_cas(0x20, MemAccessSize::U64, 123, 200)
        .expect("atomic cas");
    assert_eq!(old, 123);
    assert_eq!(
        view.read(0x20, MemAccessSize::U64).expect("read after cas"),
        200
    );
    assert!(matches!(
        view.read(0, MemAccessSize::U128),
        Err(RhetError::InvalidAccessSize(16))
    ));

    let data: Vec<u8> = (0..(256 * 1024 + 256))
        .map(|index| (index % 251) as u8)
        .collect();
    let offset = 0x1000u64;
    view.write_bulk(offset, &data).expect("bulk write");
    let mut back = vec![0u8; data.len()];
    view.read_bulk(offset, &mut back).expect("bulk read");
    assert_eq!(back, data);

    let metrics = boundary.metrics_snapshot();
    let value = |name: &str| {
        metrics
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| *value)
            .unwrap_or(0)
    };
    assert!(value("mem_write") >= 2);
    assert!(value("mem_write_bytes") >= data.len() as u64);
    assert!(value("mem_read_bytes") >= data.len() as u64);
    assert_eq!(value("mem_atomic"), 2);
    let evidence = boundary.evidence().expect("evidence");
    assert_eq!(evidence["adapter"], "test_double");
    assert_eq!(evidence["endpoint_scheme"], "inproc");
    assert_eq!(evidence["protocol_version"], 1);
}

#[test]
fn external_chunked_write_failure_leaves_no_partial_data() {
    let mut config = TestDoubleConfig::new();
    config.fail_op_with_detail(
        "mem_write_commit",
        ResponseStatus::InternalError,
        Some("injected commit failure".into()),
    );
    let (config, observer) = config.with_observer();
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x50000, 0x200000)],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    let view = &build.window_views[0];
    let data = vec![0xa5u8; 256 * 1024 + 256];
    let error = view.write_bulk(0x1000, &data).expect_err("commit failure");
    assert!(matches!(error, RhetError::Internal(_)), "{error}");
    assert!(error.to_string().contains("injected commit failure"));
    let mut probe = vec![0xffu8; 16];
    view.read_bulk(0x1000, &mut probe)
        .expect("read after failed write");
    assert_eq!(probe, vec![0u8; 16], "failed write must not be partial");
    let obs = observer.lock().unwrap();
    let ops: Vec<&str> = obs.requests.iter().map(|(op, _)| op.as_str()).collect();
    assert!(ops.contains(&"mem_write_abort"), "{ops:?}");
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(key, value)| key == "mem_write.status.internal_error" && *value == 1));
    assert_eq!(boundary.state(), BoundaryState::Armed);
}

#[test]
fn external_mem_bus_chunked_write_failure_is_atomic_across_chunks() {
    let (config, observer) = TestDoubleConfig::new()
        .fail_write_chunk_on_call(5)
        .with_observer();
    let mut build = build_external(
        vec![external_window(
            0,
            WindowSide::A,
            0x1000,
            0x300000,
            0x200000,
        )],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    let view = build.window_views.remove(0);
    let unit: Arc<Mutex<Box<dyn rhetsim_core::unit::Unit>>> = Arc::new(Mutex::new(Box::new(view)));
    let target: Arc<dyn MemTarget> = Arc::new(rhetsim_core::mem_handle::UnitMemTarget::new(unit));
    let mut bus = MemBus::new("ext-dma");
    bus.map(target, 0x1000, MemAttrs::rw(), None)
        .expect("map external window");
    let data = vec![0xa5u8; 2 * 1024 * 1024 + 256 * 1024];
    let error = bus
        .write_bytes(0x1000, &data, 0, SecurityWorld::Normal)
        .expect_err("second MemBus chunk must fail");
    assert!(matches!(error, RhetError::Internal(_)), "{error}");
    assert!(error.to_string().contains("injected write chunk failure"));
    for offset in [0x1000u64, 0x1000 + 1024 * 1024] {
        let probe = bus
            .read_bytes(offset, 16, 0, SecurityWorld::Normal)
            .expect("read back after failed write");
        assert!(
            probe.iter().all(|byte| *byte == 0),
            "failed logical write left partial data at {offset:#x}: {probe:?}"
        );
    }
    let obs = observer.lock().unwrap();
    let ops: Vec<&str> = obs.requests.iter().map(|(op, _)| op.as_str()).collect();
    assert!(ops.contains(&"mem_write_abort"), "{ops:?}");
    assert!(!ops.contains(&"mem_write_commit"), "{ops:?}");
}

#[test]
fn external_events_irq_local_mem_and_event_results() {
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 10,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 20,
        window: 1,
        offset: 4,
        op: TestDoubleLocalMemOp::Read { len: 4 },
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 30,
        window: 1,
        offset: 0,
        op: TestDoubleLocalMemOp::Write {
            data: vec![0xde, 0xad],
        },
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 40,
        irq_id: "irq1".into(),
        action: "pulse".into(),
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 50,
        window: 1,
        offset: 8,
        op: TestDoubleLocalMemOp::Atomic {
            access_size: 4,
            atomic_op: "add".into(),
            src: Some(5),
            expected: None,
            new_value: None,
        },
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 60,
        irq_id: "irq0".into(),
        action: "lower".into(),
    });
    let windows = vec![
        external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
        external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
    ];
    let irqs = vec![
        irq_desc("irq0", 5, IrqKind::Level),
        irq_desc("irq1", 7, IrqKind::Edge),
    ];
    let build = build_external(
        windows,
        irqs,
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    ram.write(4, MemAccessSize::U32, 0x1122_3344)
        .expect("ram init read value");
    ram.write(8, MemAccessSize::U32, 10)
        .expect("ram init atomic");
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    let sink0 = Arc::new(Sink::new());
    let sink1 = Arc::new(Sink::new());
    boundary
        .bind_irq_lines(vec![
            (
                "irq0".into(),
                IrqLine::new(sink0.clone() as Arc<dyn IrqSink>, 5),
            ),
            (
                "irq1".into(),
                IrqLine::new(sink1.clone() as Arc<dyn IrqSink>, 7),
            ),
        ])
        .expect("bind irqs");
    boundary.arm().expect("arm");
    assert_eq!(boundary.next_event_ns(), Some(10));
    boundary.sync(10).expect("sync 10");
    assert_eq!(sink0.raise_count(), 1);
    assert_eq!(boundary.next_event_ns(), Some(20));
    boundary.sync(20).expect("sync 20");
    assert_eq!(boundary.next_event_ns(), Some(30));
    boundary.sync(30).expect("sync 30");
    let mut written = [0u8; 2];
    ram.read_bulk(0, &mut written).expect("ram read write");
    assert_eq!(written, [0xde, 0xad]);
    assert_eq!(boundary.next_event_ns(), Some(40));
    boundary.sync(40).expect("sync 40");
    assert_eq!(sink1.pulse_count(), 1);
    assert_eq!(sink1.pulsed(), vec![7]);
    assert_eq!(boundary.next_event_ns(), Some(50));
    boundary.sync(50).expect("sync 50");
    assert_eq!(
        ram.read(8, MemAccessSize::U32).expect("ram atomic result"),
        15
    );
    assert_eq!(boundary.next_event_ns(), Some(60));
    boundary.sync(60).expect("sync 60");
    assert_eq!(sink0.lower_count(), 1);
    assert_eq!(boundary.next_event_ns(), None);

    let obs = observer.lock().unwrap();
    let delivered: Vec<&Vec<rhetsim_external::EventResult>> = obs
        .requests
        .iter()
        .filter(|(op, results)| op == "sync" && !results.is_empty())
        .map(|(_, results)| results)
        .collect();
    assert_eq!(delivered.len(), 3);
    assert_eq!(delivered[0][0].event_id, 2);
    assert_eq!(delivered[0][0].data.as_deref(), Some("44332211"));
    assert_eq!(delivered[1][0].event_id, 3);
    assert_eq!(delivered[1][0].status, ResponseStatus::Ok);
    assert_eq!(delivered[2][0].event_id, 5);
    assert_eq!(delivered[2][0].old, Some(10));
}

#[test]
fn external_irq_idempotent_and_lifecycle_cleanup() {
    let mut config = TestDoubleConfig::new();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 10,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 15,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 20,
        irq_id: "irq0".into(),
        action: "lower".into(),
    });
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        vec![irq_desc("irq0", 5, IrqKind::Level)],
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let sink = Arc::new(Sink::new());
    boundary
        .bind_irq_lines(vec![(
            "irq0".into(),
            IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 5),
        )])
        .expect("bind");
    boundary.arm().expect("arm");
    boundary.sync(10).expect("raise");
    boundary.sync(15).expect("duplicate raise");
    assert_eq!(sink.raise_count(), 1, "level raise is idempotent");
    boundary.quiesce().expect("quiesce");
    assert_eq!(boundary.state(), BoundaryState::Quiesced);
    assert_eq!(sink.lower_count(), 1, "quiesce lowers latched level line");
    assert!(matches!(
        build.window_views[0].read(0, MemAccessSize::U8),
        Err(RhetError::InvalidState(_))
    ));
    boundary.arm().expect("re-arm");
    assert_eq!(boundary.epoch(), 1, "quiesce re-arm starts a new epoch");
    boundary.reset().expect("reset");
    assert_eq!(boundary.state(), BoundaryState::Created);
    assert_eq!(boundary.epoch(), 2);
    boundary.arm().expect("arm new epoch");
    assert_eq!(boundary.epoch(), 2);
    assert_eq!(boundary.state(), BoundaryState::Armed);
    build.window_views[0]
        .read(0, MemAccessSize::U8)
        .expect("read after reset re-arm");
    boundary.shutdown().expect("shutdown");
    assert_eq!(boundary.state(), BoundaryState::Created);
}

#[test]
fn external_power_off_drops_events_and_returns_target_off() {
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 10,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 10,
        window: 1,
        offset: 0,
        op: TestDoubleLocalMemOp::Write {
            data: vec![1, 2, 3, 4],
        },
    });
    let windows = vec![
        external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
        external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
    ];
    let build = build_external(
        windows,
        vec![irq_desc("irq0", 5, IrqKind::Level)],
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach");
    let sink = Arc::new(Sink::new());
    boundary
        .bind_irq_lines(vec![(
            "irq0".into(),
            IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 5),
        )])
        .expect("bind");
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    boundary.set_checker(Arc::clone(&checker) as Arc<dyn Checker>);
    boundary.arm().expect("arm");
    boundary
        .set_power_state(BoundarySideId::A, rhetsim_kit::DomainPowerState::Off)
        .expect("power off");
    assert!(matches!(
        build.window_views[0].read(0, MemAccessSize::U8),
        Err(RhetError::TargetOff(_))
    ));
    boundary.sync(10).expect("sync while off");
    assert_eq!(sink.raise_count(), 0);
    let mut bytes = [0u8; 4];
    ram.read_bulk(0, &mut bytes).expect("ram read");
    assert_eq!(bytes, [0u8; 4], "dropped local_mem write must not apply");
    boundary.sync(20).expect("sync drain results");
    {
        let obs = observer.lock().unwrap();
        let last = obs.requests.last().expect("sync observed");
        assert_eq!(last.0, "sync");
        assert_eq!(last.1.len(), 1);
        assert_eq!(last.1[0].status, ResponseStatus::TargetOff);
    }
    assert!(checker
        .violations()
        .iter()
        .any(|violation| violation.rule == "external_target_off"));
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "events_dropped" && *value >= 2));
}

#[test]
fn external_side_b_coverage_and_fault_handling() {
    // Uncovered side-b target is rejected at bus attach (realize).
    let build = build_external(
        vec![external_window(
            0,
            WindowSide::B,
            0x3000,
            0x1000,
            0x7000_0000,
        )],
        Vec::new(),
        TestDoubleConfig::new(),
        Vec::new(),
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    let bus = local_bus(&ram, 0x8000_0000);
    let error = boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect_err("uncovered side-b target");
    assert!(matches!(error, RhetError::RealizeFailed(_)), "{error}");
    assert!(error.to_string().contains("not fully covered"));

    // Undeclared IRQ is a protocol error and faults the boundary stably.
    let mut config = TestDoubleConfig::new();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 5,
        irq_id: "missing".into(),
        action: "raise".into(),
    });
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        vec![irq_desc("irq0", 5, IrqKind::Level)],
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let sink = Arc::new(Sink::new());
    boundary
        .bind_irq_lines(vec![(
            "irq0".into(),
            IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 5),
        )])
        .expect("bind");
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    boundary.set_checker(Arc::clone(&checker) as Arc<dyn Checker>);
    boundary.arm().expect("arm");
    let first = boundary.sync(5).expect_err("unknown irq");
    assert!(matches!(first, RhetError::ProtocolError(_)), "{first}");
    let second = boundary.sync(6).expect_err("faulted boundary");
    assert!(matches!(second, RhetError::ProtocolError(_)), "{second}");
    let view_error = build.window_views[0]
        .read(0, MemAccessSize::U8)
        .expect_err("faulted access");
    assert!(matches!(view_error, RhetError::ProtocolError(_)));
    assert!(checker
        .violations()
        .iter()
        .any(|violation| violation.rule == "external_protocol"));
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "faults" && *value == 1));
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "protocol_errors" && *value >= 1));

    // Kind mismatch is fail-closed.
    let mut config = TestDoubleConfig::new();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 5,
        irq_id: "irq0".into(),
        action: "pulse".into(),
    });
    let build = build_external(
        Vec::new(),
        vec![irq_desc("irq0", 5, IrqKind::Level)],
        config,
        Vec::new(),
        None,
    );
    let mut boundary = build.boundary;
    boundary
        .bind_irq_lines(vec![(
            "irq0".into(),
            IrqLine::new(Arc::new(Sink::new()) as Arc<dyn IrqSink>, 5),
        )])
        .expect("bind");
    boundary.arm().expect("arm");
    let error = boundary.sync(5).expect_err("kind mismatch");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");

    // Connection fault faults the boundary and prevents silent retry.
    let mut config = TestDoubleConfig::new();
    config.disconnect_on_request(2);
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    let error = build.window_views[0]
        .read(0, MemAccessSize::U8)
        .expect_err("injected disconnect");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    let again = build.window_views[0]
        .read(0, MemAccessSize::U8)
        .expect_err("fault stays");
    assert!(matches!(again, RhetError::ProtocolError(_)));
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "faults" && *value == 1));
}

#[test]
fn external_status_error_mapping() {
    let cases = [
        (ResponseStatus::Unmapped, "unmapped"),
        (ResponseStatus::PermissionDenied, "permission"),
        (ResponseStatus::TargetOff, "target off"),
        (ResponseStatus::InvalidState, "invalid state"),
        (ResponseStatus::NotSupported, "not supported"),
        (ResponseStatus::ProtocolError, "protocol"),
        (ResponseStatus::InternalError, "internal"),
    ];
    for (status, detail) in cases {
        let mut config = TestDoubleConfig::new();
        config.fail_op_with_detail("mem_read", status, Some(detail.into()));
        let build = build_external(
            vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
            Vec::new(),
            config,
            vec![(UnitId::new("root::ext0__extwin0"), 0)],
            None,
        );
        let mut boundary = build.boundary;
        boundary.arm().expect("arm");
        let error = build.window_views[0]
            .read(0, MemAccessSize::U8)
            .expect_err("injected status");
        let mapped = match status {
            ResponseStatus::Unmapped => matches!(error, RhetError::AddressNotMapped(_)),
            ResponseStatus::PermissionDenied => matches!(error, RhetError::PermissionDenied(_)),
            ResponseStatus::TargetOff => matches!(error, RhetError::TargetOff(_)),
            ResponseStatus::InvalidState => matches!(error, RhetError::InvalidState(_)),
            ResponseStatus::NotSupported => matches!(error, RhetError::NotSupported(_)),
            ResponseStatus::ProtocolError => matches!(error, RhetError::ProtocolError(_)),
            ResponseStatus::InternalError => matches!(error, RhetError::Internal(_)),
            ResponseStatus::Ok => false,
        };
        assert!(mapped, "status {status:?} mapped to {error:?}");
        if status == ResponseStatus::ProtocolError {
            let metrics = boundary.metrics_snapshot();
            assert!(metrics
                .iter()
                .any(|(name, value)| name == "faults" && *value == 1));
            assert!(matches!(boundary.sync(1), Err(RhetError::ProtocolError(_))));
        } else {
            assert_eq!(boundary.state(), BoundaryState::Armed);
        }
    }
}

#[test]
fn external_backward_sync_time_faults_closed() {
    let (config, observer) = TestDoubleConfig::new().with_observer();
    let build = build_external(Vec::new(), Vec::new(), config, Vec::new(), None);
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    boundary.sync(10).expect("forward sync");
    let error = boundary.sync(5).expect_err("backwards sync must fault");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "faults" && *value == 1));
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "protocol_errors" && *value == 1));
    let error = boundary.sync(20).expect_err("fault must stay closed");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    let obs = observer.lock().unwrap();
    let syncs = obs.requests.iter().filter(|(op, _)| op == "sync").count();
    assert_eq!(syncs, 1, "faulted boundary must not send more syncs");
}

#[test]
fn external_boundary_determinism_and_multi_instance_isolation() {
    let make_timeline = || Timeline::handle(7);
    let run = |timeline: rhetsim_core::time::TimelineHandle, value: u8| {
        let mut config = TestDoubleConfig::new();
        config.schedule_event(TestDoubleEvent::Irq {
            time_ns: 10,
            irq_id: "irq0".into(),
            action: "raise".into(),
        });
        config.schedule_event(TestDoubleEvent::LocalMem {
            time_ns: 20,
            window: 1,
            offset: 0,
            op: TestDoubleLocalMemOp::Write {
                data: vec![value, value],
            },
        });
        let windows = vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
        ];
        let build = build_external(
            windows,
            vec![irq_desc("irq0", 5, IrqKind::Level)],
            config,
            vec![(UnitId::new("root::ext0__extwin0"), 0)],
            Some(timeline),
        );
        let mut boundary = build.boundary;
        let ram = LocalRam::new(0x1000);
        let bus = local_bus(&ram, 0x8000_0000);
        boundary
            .attach_mem_bus(BoundarySideId::A, bus)
            .expect("attach");
        let sink = Arc::new(Sink::new());
        boundary
            .bind_irq_lines(vec![(
                "irq0".into(),
                IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 5),
            )])
            .expect("bind");
        boundary.arm().expect("arm");
        boundary.sync(10).expect("sync10");
        boundary.sync(20).expect("sync20");
        let mut written = [0u8; 2];
        ram.read_bulk(0, &mut written).expect("ram read");
        written
    };
    let timeline_a = make_timeline();
    let timeline_b = make_timeline();
    let written_a = run(Arc::clone(&timeline_a), 0x11);
    let written_b = run(Arc::clone(&timeline_b), 0x11);
    assert_eq!(written_a, [0x11, 0x11]);
    assert_eq!(written_b, [0x11, 0x11]);
    let jsonl_a = timeline_a.lock().unwrap().to_jsonl();
    let jsonl_b = timeline_b.lock().unwrap().to_jsonl();
    assert_eq!(jsonl_a, jsonl_b, "deterministic event timeline");
    assert!(jsonl_a.contains("boundary.ext.arm"));
    assert!(jsonl_a.contains("boundary.ext.irq"));
    assert!(jsonl_a.contains("boundary.ext.local_mem"));

    // Observed and regular external-boundary events share the Timeline
    // retention cap instead of growing without bound.
    let capped = Arc::new(Mutex::new(Timeline::with_max_events(7, 2)));
    assert_eq!(run(Arc::clone(&capped), 0x11), [0x11, 0x11]);
    let guard = capped.lock().unwrap();
    assert_eq!(guard.len(), 2);
    assert!(guard.truncated() > 0);
    assert!(guard.to_jsonl().contains("\"truncated\":"));

    // Multi-instance isolation: two boundaries have independent adapter state.
    let build_one = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        Vec::new(),
        TestDoubleConfig::new(),
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let build_two = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        Vec::new(),
        TestDoubleConfig::new(),
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut one = build_one.boundary;
    let mut two = build_two.boundary;
    one.arm().expect("arm one");
    two.arm().expect("arm two");
    build_one.window_views[0]
        .write(0, MemAccessSize::U32, 0x1111)
        .expect("write one");
    build_two.window_views[0]
        .write(0, MemAccessSize::U32, 0x2222)
        .expect("write two");
    assert_eq!(
        build_one.window_views[0]
            .read(0, MemAccessSize::U32)
            .expect("read one"),
        0x1111
    );
    assert_eq!(
        build_two.window_views[0]
            .read(0, MemAccessSize::U32)
            .expect("read two"),
        0x2222
    );
}

#[test]
fn external_event_results_budget_accepts_large_valid_and_faults_hostile() {
    // Four 32 KiB read results (~256 KiB of hex) delivered in one response
    // stay within the 384 KiB request budget and are acknowledged together.
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    for _ in 0..4 {
        config.schedule_event(TestDoubleEvent::LocalMem {
            time_ns: 10,
            window: 1,
            offset: 0,
            op: TestDoubleLocalMemOp::Read { len: 32 * 1024 },
        });
    }
    let window_size = 64 * 1024;
    let build = build_external(
        vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, window_size, 0x8000_0000),
        ],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(window_size as usize);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    boundary.set_checker(Arc::clone(&checker) as Arc<dyn Checker>);
    boundary.arm().expect("arm");
    boundary.sync(10).expect("sync applies four read events");
    // Flush all four queued results in one request; the cumulative payload
    // must stay valid and below the frame limit.
    boundary.sync(20).expect("sync flushes large event results");
    assert_eq!(boundary.state(), BoundaryState::Armed);
    assert!(checker.violations().is_empty());
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "protocol_errors" && *value == 0));
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "events_applied" && *value == 4));
    let obs = observer.lock().unwrap();
    let last = obs.requests.last().expect("flush request observed");
    assert_eq!(last.0, "sync");
    assert_eq!(last.1.len(), 4);
    assert!(last
        .1
        .iter()
        .all(|result| result.status == ResponseStatus::Ok));

    // Four 64 KiB reads delivered by one response exceed the cumulative
    // budget on the third result; the boundary faults and clears the queue.
    let mut hostile = TestDoubleConfig::new();
    for _ in 0..4 {
        hostile.schedule_event(TestDoubleEvent::LocalMem {
            time_ns: 10,
            window: 1,
            offset: 0,
            op: TestDoubleLocalMemOp::Read { len: 64 * 1024 },
        });
    }
    let build = build_external(
        vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, 0x20000, 0x8000_0000),
        ],
        Vec::new(),
        hostile,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x20000);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    boundary.arm().expect("arm");
    let error = boundary.sync(10).expect_err("budget overflow faults");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    assert!(
        error.to_string().contains("event_results serialized size"),
        "{error}"
    );
    assert_eq!(boundary.next_event_ns(), None);
    let again = boundary.sync(20).expect_err("fault persists");
    assert!(matches!(again, RhetError::ProtocolError(_)));
    let metrics = boundary.metrics_snapshot();
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "faults" && *value == 1));
    assert!(metrics
        .iter()
        .any(|(name, value)| name == "protocol_errors" && *value >= 1));
}

#[test]
fn external_next_event_ns_is_armed_only_and_cleared_on_quiesce_reset_fault() {
    let mut config = TestDoubleConfig::new();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 10,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 20,
        irq_id: "irq0".into(),
        action: "lower".into(),
    });
    let build = build_external(
        Vec::new(),
        vec![irq_desc("irq0", 5, IrqKind::Level)],
        config,
        Vec::new(),
        None,
    );
    let mut boundary = build.boundary;
    let sink = Arc::new(Sink::new());
    boundary
        .bind_irq_lines(vec![(
            "irq0".into(),
            IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 5),
        )])
        .expect("bind");
    boundary.arm().expect("arm");
    assert_eq!(boundary.next_event_ns(), Some(10));
    boundary.quiesce().expect("quiesce");
    assert_eq!(boundary.next_event_ns(), None, "quiesced hides deadline");
    boundary.arm().expect("re-arm");
    assert_eq!(boundary.next_event_ns(), Some(10));
    boundary.reset().expect("reset");
    assert_eq!(boundary.next_event_ns(), None, "reset clears deadline");

    let mut fault_config = TestDoubleConfig::new();
    fault_config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 5,
        irq_id: "missing".into(),
        action: "raise".into(),
    });
    fault_config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 10,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    let build = build_external(
        Vec::new(),
        vec![irq_desc("irq0", 5, IrqKind::Level)],
        fault_config,
        Vec::new(),
        None,
    );
    let mut boundary = build.boundary;
    boundary
        .bind_irq_lines(vec![(
            "irq0".into(),
            IrqLine::new(Arc::new(Sink::new()) as Arc<dyn IrqSink>, 5),
        )])
        .expect("bind");
    boundary.arm().expect("arm");
    assert_eq!(boundary.next_event_ns(), Some(5));
    let error = boundary.sync(5).expect_err("unknown irq faults");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    assert_eq!(boundary.next_event_ns(), None, "fault clears deadline");
}

#[test]
fn external_sync_same_epoch_time_is_deduplicated() {
    let (config, observer) = TestDoubleConfig::new().with_observer();
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    boundary.arm().expect("arm");
    boundary.sync(10).expect("sync 10");
    boundary.sync(10).expect("same epoch/time sync is a no-op");
    boundary.sync(20).expect("sync 20");
    let obs = observer.lock().unwrap();
    let syncs = obs.requests.iter().filter(|(op, _)| op == "sync").count();
    assert_eq!(
        syncs, 2,
        "duplicate same-time sync must not hit the adapter"
    );
}

#[test]
fn external_arm_keeps_time_zero_event_ack_and_restores_on_handshake_failure() {
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 0,
        window: 1,
        offset: 0,
        op: TestDoubleLocalMemOp::Read { len: 4 },
    });
    config.disconnect_on_request(3);
    let build = build_external(
        vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
        ],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    boundary.arm().expect("arm receives t=0 event");
    boundary.quiesce().expect("quiesce keeps queued ack");
    let error = boundary.arm().expect_err("injected handshake disconnect");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    boundary
        .arm()
        .expect("re-arm after failed handshake restores ack");
    let obs = observer.lock().unwrap();
    let restored = obs.requests.iter().any(|(op, results)| {
        op == "hello"
            && results
                .iter()
                .any(|result| result.event_id == 1 && result.status == ResponseStatus::Ok)
    });
    assert!(
        restored,
        "restored hello ack was not sent: {:?}",
        obs.requests
    );
}

#[test]
fn external_zero_length_bulk_still_checks_state_and_power() {
    let build = build_external(
        vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
        Vec::new(),
        TestDoubleConfig::new(),
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let view = &build.window_views[0];
    let mut empty = [];
    assert!(matches!(
        view.read_bulk(0, &mut empty),
        Err(RhetError::InvalidState(_))
    ));
    assert!(matches!(
        view.write_bulk(0, &[]),
        Err(RhetError::InvalidState(_))
    ));
    boundary.arm().expect("arm");
    boundary
        .set_power_state(BoundarySideId::A, rhetsim_kit::DomainPowerState::Off)
        .expect("power off");
    assert!(matches!(
        view.read_bulk(0, &mut empty),
        Err(RhetError::TargetOff(_))
    ));
    assert!(matches!(
        view.write_bulk(0, &[]),
        Err(RhetError::TargetOff(_))
    ));
}

#[test]
fn external_atomic_old_is_masked_and_event_range_overflow_is_reported() {
    let (mut config, observer) = TestDoubleConfig::new()
        .with_dirty_atomic_old()
        .with_observer();
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 10,
        window: 1,
        offset: u64::MAX,
        op: TestDoubleLocalMemOp::Read { len: 8 },
    });
    let build = build_external(
        vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
        ],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    let view = &build.window_views[0];
    boundary.arm().expect("arm");
    view.write(0, MemAccessSize::U32, 0x1122_3344)
        .expect("seed atomic");
    let old = view
        .atomic_rmw(0, MemAccessSize::U32, AtomicOp::Add, 0)
        .expect("atomic add");
    assert_eq!(
        old, 0x1122_3344,
        "adapter old must be masked to access width"
    );
    boundary
        .sync(10)
        .expect("overflow event becomes Unmapped result");
    boundary.sync(20).expect("flush event result");
    let obs = observer.lock().unwrap();
    let last = obs.requests.last().expect("flush observed");
    assert_eq!(last.1[0].status, ResponseStatus::Unmapped);
    assert!(
        last.1[0]
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("overflows")),
        "{:?}",
        last.1[0].detail
    );
}

#[test]
fn canonical_digest_ignores_adapter_detail() {
    let reset_digest = |detail: &str| {
        let mut config = TestDoubleConfig::new();
        config.fail_op_with_detail(
            "reset",
            ResponseStatus::ProtocolError,
            Some(detail.to_string()),
        );
        let timeline = Timeline::handle(7);
        let build = build_external(
            vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
            Vec::new(),
            config,
            vec![(UnitId::new("root::ext0__extwin0"), 0)],
            Some(Arc::clone(&timeline)),
        );
        let mut boundary = build.boundary;
        boundary.arm().expect("arm");
        let error = boundary.reset().expect_err("reset failure faults");
        assert!(error.to_string().contains(detail), "{error}");
        let evidence = boundary.evidence().expect("evidence");
        let fault = evidence["fault"].as_str().unwrap_or("").to_string();
        assert!(
            !fault.contains(detail),
            "detail leaked into evidence: {fault}"
        );
        let digest = timeline.lock().unwrap().canonical_sha256();
        (digest, evidence["fault_kind"].clone(), fault)
    };
    let one = reset_digest("adapter-secret-one");
    let two = reset_digest("adapter-secret-two");
    assert_eq!(
        one, two,
        "canonical timeline/evidence must not depend on adapter detail"
    );

    let arm_digest = |detail: &str| {
        let mut config = TestDoubleConfig::new();
        config.fail_op_with_detail(
            "hello",
            ResponseStatus::ProtocolError,
            Some(detail.to_string()),
        );
        let timeline = Timeline::handle(7);
        let build = build_external(
            vec![external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000)],
            Vec::new(),
            config,
            vec![(UnitId::new("root::ext0__extwin0"), 0)],
            Some(Arc::clone(&timeline)),
        );
        let mut boundary = build.boundary;
        let error = boundary.arm().expect_err("hello failure");
        assert!(error.to_string().contains(detail), "{error}");
        let digest = timeline.lock().unwrap().canonical_sha256();
        digest
    };
    assert_eq!(
        arm_digest("arm-secret-one"),
        arm_digest("arm-secret-two"),
        "arm_failed canonical timeline must not include adapter detail"
    );
}

#[test]
fn external_reset_retains_response_event_ack_for_next_arm() {
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    config.schedule_reset_event(TestDoubleEvent::LocalMem {
        time_ns: 0,
        window: 1,
        offset: 0,
        op: TestDoubleLocalMemOp::Read { len: 4 },
    });
    let build = build_external(
        vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
        ],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    boundary.arm().expect("arm");
    boundary.reset().expect("reset applies response event");
    boundary.arm().expect("re-arm after reset");
    let obs = observer.lock().unwrap();
    let hello_with_ack = obs.requests.iter().any(|(op, results)| {
        op == "hello"
            && results
                .iter()
                .any(|result| result.event_id == 1 && result.status == ResponseStatus::Ok)
    });
    assert!(
        hello_with_ack,
        "reset response event ack was not sent on next hello: {:?}",
        obs.requests
    );
}

#[test]
fn external_shutdown_sends_pending_event_results() {
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 0,
        window: 1,
        offset: 0,
        op: TestDoubleLocalMemOp::Read { len: 4 },
    });
    let build = build_external(
        vec![
            external_window(0, WindowSide::A, 0x1000, 0x1000, 0x2000),
            external_window(1, WindowSide::B, 0x3000, 0x1000, 0x8000_0000),
        ],
        Vec::new(),
        config,
        vec![(UnitId::new("root::ext0__extwin0"), 0)],
        None,
    );
    let mut boundary = build.boundary;
    let ram = LocalRam::new(0x1000);
    let bus = local_bus(&ram, 0x8000_0000);
    boundary
        .attach_mem_bus(BoundarySideId::A, bus)
        .expect("attach bus");
    boundary.arm().expect("arm queues t0 event ack");
    boundary.shutdown().expect("shutdown sends pending ack");
    let obs = observer.lock().unwrap();
    let shutdown = obs
        .requests
        .iter()
        .find(|(op, _)| op == "shutdown")
        .expect("shutdown request observed");
    assert!(
        shutdown
            .1
            .iter()
            .any(|result| result.event_id == 1 && result.status == ResponseStatus::Ok),
        "pending ack missing from shutdown request: {:?}",
        shutdown.1
    );
}
