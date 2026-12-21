//! A5.2 — boundary-owned DMA port integration tests.

use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::qos::QosArbitration;
use rhetsim_core::security::SecurityWorld;
use rhetsim_kit::{
    ComponentCatalog, DmaDirection, DmaPortGuestMem, DmaRequest, DmaStatus, DomainPath,
    ExecutionBinding,
};
use rhetsim_manifest::{
    BoundaryDesc, BoundaryKind, BoundaryOwner, BoundarySideDesc, BoundarySideId, BoundarySync,
    BusDesc, DmaPortDesc, DomainDesc, ExpandedManifest, ExpandedUnit, Expander, FabricPortDesc,
    FabricQosDesc, FabricRouteDesc, IommuPermsDesc, MemTargetDesc, PcieFunctionDesc, StreamDesc,
    TranslationDomainDesc, TranslationMapDesc, Validator, EXPANDED_SCHEMA_VERSION,
};
use rhetsim_realizer::Realizer;
use std::sync::Arc;

fn unit(id: &str, kind: &str, config: serde_json::Value) -> ExpandedUnit {
    ExpandedUnit {
        id: id.to_string(),
        kind: kind.to_string(),
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: None,
        config,
        execution: None,
        depends_on: Vec::new(),
    }
}

fn domain(
    id: &str,
    parent: Option<&str>,
    units: Vec<ExpandedUnit>,
    buses: Vec<BusDesc>,
) -> DomainDesc {
    DomainDesc {
        id: id.to_string(),
        parent: parent.map(str::to_string),
        execution: if parent.is_none() {
            ExecutionBinding::Inherit
        } else {
            ExecutionBinding::Passive
        },
        always_on: false,
        boot: None,
        units,
        buses,
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    }
}

fn side(domain: &str) -> BoundarySideDesc {
    BoundarySideDesc {
        domain: domain.to_string(),
        view: None,
        bus: None,
        window_base: 0,
        window_size: 0,
        irq: None,
        irq_sink: None,
    }
}

fn manifest() -> ExpandedManifest {
    let translation = BoundaryDesc {
        id: "smmu0".to_string(),
        kind: BoundaryKind::TranslationDomain,
        owner: BoundaryOwner::Platform,
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![side("root"), side("dev0")],
        dma_ports: vec![
            DmaPortDesc {
                id: "dev0.dma0".to_string(),
                requester_side: BoundarySideId::B,
                target_side: BoundarySideId::A,
                stream_id: 7,
                target_bus: Some("sys".to_string()),
                translation: Some("smmu0".to_string()),
                identity: false,
                priority: None,
            },
            DmaPortDesc {
                id: "dev0.dma1".to_string(),
                requester_side: BoundarySideId::B,
                target_side: BoundarySideId::A,
                stream_id: 9,
                target_bus: Some("sys".to_string()),
                translation: None,
                identity: true,
                priority: None,
            },
        ],
        translation: Some(TranslationDomainDesc {
            streams: vec![StreamDesc {
                id: 7,
                domain: Some("dev0".to_string()),
            }],
            mappings: vec![TranslationMapDesc {
                stream: 7,
                iova_start: 0x1000,
                iova_end: 0x2000,
                pa_start: 0x8000_0000,
                perms: IommuPermsDesc::Rw,
            }],
            default_domain: None,
            ats: false,
            pri: false,
        }),
        ..BoundaryDesc::default()
    };
    ExpandedManifest {
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "dma-port".to_string(),
        boot: Default::default(),
        domains: vec![
            domain(
                "root",
                None,
                vec![unit(
                    "dram0",
                    "rhetsim-mem-dram",
                    serde_json::json!({"size": 4096, "base": 0x8000_0000u64}),
                )],
                vec![BusDesc::Mem {
                    id: "sys".to_string(),
                    overlap: false,
                    initiators: Vec::new(),
                    targets: vec![MemTargetDesc {
                        unit: "dram0".to_string(),
                        base: 0x8000_0000,
                        size: None,
                        visible_to: None,
                    }],
                }],
            ),
            domain(
                "dev0",
                Some("root"),
                vec![unit(
                    "npu0",
                    "rhetsim-npu-selfdef",
                    serde_json::json!({
                        "base": 0x1000_1000u64,
                        "dma_port": "dev0.dma0",
                    }),
                )],
                Vec::new(),
            ),
        ],
        boundaries: vec![translation, pcie_function()],
        power_grants: Vec::new(),
        profile: None,
    }
}

fn pcie_function() -> BoundaryDesc {
    BoundaryDesc {
        id: "dev0.pf".to_string(),
        kind: BoundaryKind::PcieFunction,
        owner: BoundaryOwner::Composite,
        owner_unit: Some("dram0".to_string()),
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![
            BoundarySideDesc {
                domain: "root".to_string(),
                view: Some("dram0".to_string()),
                bus: None,
                window_base: 0,
                window_size: 0,
                irq: None,
                irq_sink: None,
            },
            BoundarySideDesc {
                domain: "dev0".to_string(),
                view: Some("npu0".to_string()),
                bus: None,
                window_base: 0,
                window_size: 0,
                irq: None,
                irq_sink: None,
            },
        ],
        pcie: Some(PcieFunctionDesc {
            translation: Some("smmu0".to_string()),
            irq_domain: None,
            stream_id: Some(7),
        }),
        ..BoundaryDesc::default()
    }
}

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram");
    catalog
        .insert(rhetsim_npu_selfdef::npu_class().expect("npu class"))
        .expect("insert npu");
    catalog
}

fn platform() -> rhetsim_realizer::Platform {
    Realizer::with_catalog(Arc::new(catalog()))
        .realize_expanded(&manifest(), std::path::Path::new("."))
        .expect("realize platform")
}

#[test]
fn builds_ports_and_binds_the_target_bus() {
    let platform = platform();
    assert_eq!(platform.dma_ports.len(), 2);
    let port = platform
        .dma_ports
        .get("dev0.dma0")
        .expect("translated port");
    assert!(port.has_target());
    assert_eq!(port.requester().stream, 7);
    assert_eq!(port.requester().domain, DomainPath::new("dev0"));
    assert_eq!(port.requester().unit, None);
    let identity = platform.dma_ports.get("dev0.dma1").expect("identity port");
    assert!(identity.has_target());
    assert!(identity.translation().is_none());
}

#[test]
fn translated_and_identity_ports_reach_root_memory() {
    let platform = platform();
    let port = platform
        .dma_ports
        .get("dev0.dma0")
        .expect("translated port");
    let write = DmaRequest {
        iova: 0x1000,
        len: 4,
        direction: DmaDirection::Write,
        world: SecurityWorld::Normal,
        tag: 1,
        priority: None,
    };
    let completion = port.write(&write, &[1, 2, 3, 4]);
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(completion.pa, 0x8000_0000);
    assert_eq!(completion.tag, 1);

    let (completion, data) = port.read(&DmaRequest {
        iova: 0x1000,
        len: 4,
        direction: DmaDirection::Read,
        world: SecurityWorld::Normal,
        tag: 2,
        priority: None,
    });
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(data, vec![1, 2, 3, 4]);
    assert_eq!(port.stats().bytes, 8);

    let root = platform
        .domain(&DomainPath::new("root"))
        .expect("root domain");
    let bus = root.buses.mem_buses.get("sys").expect("root memory bus");
    assert_eq!(
        bus.read_bytes(0x8000_0000, 4, 7, SecurityWorld::Normal)
            .expect("root read"),
        vec![1, 2, 3, 4]
    );

    let identity = platform.dma_ports.get("dev0.dma1").expect("identity port");
    let completion = identity.write(
        &DmaRequest {
            iova: 0x8000_0100,
            len: 4,
            direction: DmaDirection::Write,
            world: SecurityWorld::Normal,
            tag: 3,
            priority: None,
        },
        &[9, 9, 9, 9],
    );
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(completion.pa, 0x8000_0100);
    assert_eq!(
        bus.read_bytes(0x8000_0100, 4, 9, SecurityWorld::Normal)
            .expect("identity read"),
        vec![9, 9, 9, 9]
    );
}

#[test]
fn unmapped_iova_reports_a_translation_fault() {
    let platform = platform();
    let port = platform
        .dma_ports
        .get("dev0.dma0")
        .expect("translated port");
    let (completion, _) = port.read(&DmaRequest {
        iova: 0x3000,
        len: 4,
        direction: DmaDirection::Read,
        world: SecurityWorld::Normal,
        tag: 4,
        priority: None,
    });
    assert_eq!(completion.status, DmaStatus::TranslationFault);
    assert_eq!(port.stats().faults, 1);
}

#[test]
fn pcie_function_reset_invalidates_the_shared_translation_stream() {
    let mut platform = platform();
    let boundary = platform
        .boundaries
        .iter_mut()
        .find(|boundary| boundary.id().as_str() == "dev0.pf")
        .expect("pcie_function boundary");
    boundary
        .reset_function(BoundarySideId::A)
        .expect("function reset");

    let port = platform
        .dma_ports
        .get("dev0.dma0")
        .expect("translated port");
    let (completion, _) = port.read(&DmaRequest {
        iova: 0x1000,
        len: 4,
        direction: DmaDirection::Read,
        world: SecurityWorld::Normal,
        tag: 5,
        priority: None,
    });
    assert_eq!(completion.status, DmaStatus::TranslationFault);
    assert!(
        platform
            .dma_ports
            .get("dev0.dma1")
            .expect("identity port")
            .read(&DmaRequest {
                iova: 0x8000_0000,
                len: 4,
                direction: DmaDirection::Read,
                world: SecurityWorld::Normal,
                tag: 6,
                priority: None,
            })
            .0
            .status
            == DmaStatus::Ok,
        "identity port is unaffected by the function reset"
    );
}

#[test]
fn same_domain_root_root_port_targets_host_memory() {
    let translation = BoundaryDesc {
        id: "smpu0".to_string(),
        kind: BoundaryKind::TranslationDomain,
        owner: BoundaryOwner::Platform,
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![side("root"), side("root")],
        dma_ports: vec![DmaPortDesc {
            id: "root.dma".to_string(),
            requester_side: BoundarySideId::B,
            target_side: BoundarySideId::A,
            stream_id: 7,
            target_bus: None,
            translation: Some("smpu0".to_string()),
            identity: false,
            priority: None,
        }],
        translation: Some(TranslationDomainDesc {
            streams: vec![StreamDesc {
                id: 7,
                domain: Some("root".to_string()),
            }],
            mappings: vec![TranslationMapDesc {
                stream: 7,
                iova_start: 0x1000,
                iova_end: 0x2000,
                pa_start: 0x0,
                perms: IommuPermsDesc::Rw,
            }],
            default_domain: None,
            ats: false,
            pri: false,
        }),
        ..BoundaryDesc::default()
    };
    let manifest = ExpandedManifest {
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "dma-host-memory".to_string(),
        boot: Default::default(),
        domains: vec![domain(
            "root",
            None,
            vec![unit(
                "dram0",
                "rhetsim-mem-dram",
                serde_json::json!({"size": 4096, "base": 0}),
            )],
            Vec::new(),
        )],
        boundaries: vec![translation],
        power_grants: Vec::new(),
        profile: None,
    };
    let report = Validator::new()
        .validate_expanded(&manifest)
        .expect("validate expanded");
    assert!(report.is_ok(), "{:?}", report.errors);
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram");
    let platform = Realizer::with_catalog(Arc::new(catalog))
        .realize_expanded(&manifest, std::path::Path::new("."))
        .expect("realize platform");
    let port = platform.dma_ports.get("root.dma").expect("root port");
    assert!(port.has_target());
    let memory = DmaPortGuestMem::new(
        Arc::clone(&platform.dma_ports) as _,
        "root.dma",
        SecurityWorld::Normal,
    );
    use rhetsim_core::mem::GuestMem;
    memory.write_guest(0x1010, &[1, 2, 3, 4]).expect("write");
    let sram = platform.host_memory("dram0").expect("dram0 host memory");
    let mut bytes = [0u8; 4];
    sram.read_bytes(0x10, &mut bytes).expect("read backing");
    assert_eq!(bytes, [1, 2, 3, 4]);
    assert_eq!(
        memory.read_guest(0x1010, 4).expect("read"),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn author_iommu_sugar_synthesizes_translation_domain_and_dma_ports() {
    let text = r#"name = "iommu-sugar"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"

[[units]]
id = "virtio-iommu0"
kind = "rhetsim-io-virtio-iommu-pci"

[units.config]
host = "cpu0"

[[units]]
id = "virtio-rng0"
kind = "rhetsim-io-virtio-rng-pci"

[units.config]
host = "cpu0"
iommu = "virtio-iommu0"

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "null"
iommu = "virtio-iommu0"
"#;
    let manifest = rhetsim_manifest::load_from_str(text).expect("parse author manifest");
    let expanded = Expander::new()
        .expand(&manifest)
        .expect("expand author manifest");
    let boundary = expanded
        .boundaries
        .iter()
        .find(|boundary| boundary.id == "virtio-iommu0")
        .expect("synthesized translation boundary");
    assert_eq!(boundary.kind, BoundaryKind::TranslationDomain);
    assert_eq!(boundary.sides[0].domain, "root");
    assert_eq!(boundary.sides[1].domain, "root");
    let ports: Vec<_> = boundary
        .dma_ports
        .iter()
        .map(|port| port.id.as_str())
        .collect();
    assert_eq!(ports, vec!["virtio-rng0.dma", "virtio-net0.dma"]);
    assert!(boundary
        .dma_ports
        .iter()
        .all(|port| port.translation.as_deref() == Some("virtio-iommu0")));
    let report = Validator::new()
        .validate_expanded(&expanded)
        .expect("validate expanded");
    assert!(report.is_ok(), "{:?}", report.errors);

    let mut missing = expanded.clone();
    missing.boundaries.clear();
    let report = Validator::new()
        .validate_expanded(&missing)
        .expect("validate missing boundaries");
    assert!(report
        .errors
        .iter()
        .any(|error| error.contains("TranslationDomain boundary 'virtio-iommu0'")));
}

fn fabric_qos_manifest() -> ExpandedManifest {
    let fabric = BoundaryDesc {
        id: "noc0".to_string(),
        kind: BoundaryKind::FabricPort,
        owner: BoundaryOwner::Platform,
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![side("root"), side("dev0")],
        dma_ports: vec![DmaPortDesc {
            id: "dev0.dma2".to_string(),
            requester_side: BoundarySideId::B,
            target_side: BoundarySideId::A,
            stream_id: 11,
            target_bus: Some("sys".to_string()),
            translation: None,
            identity: true,
            priority: Some(3),
        }],
        fabric: Some(FabricPortDesc {
            routes: vec![FabricRouteDesc {
                side: BoundarySideId::A,
                base: 0x8000_0000,
                size: 0x1000,
                target_base: 0x8000_0000,
            }],
            qos: Some(FabricQosDesc {
                bandwidth_gbps: Some(10),
                latency_ns: Some(0),
                class: Some("best-effort".to_string()),
                queue_depth: Some(4),
                arbitration: Some(QosArbitration::Fifo),
            }),
        }),
        ..BoundaryDesc::default()
    };
    let mut manifest = manifest();
    manifest.boundaries = vec![fabric];
    manifest
}

fn fabric_qos_platform() -> rhetsim_realizer::Platform {
    Realizer::with_catalog(Arc::new(catalog()))
        .realize_expanded(&fabric_qos_manifest(), std::path::Path::new("."))
        .expect("realize platform")
}

#[test]
fn fabric_qos_boundary_shapes_dma_transactions_deterministically() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let platform = fabric_qos_platform();
    let port = platform
        .dma_ports
        .get("dev0.dma2")
        .expect("fabric dma port");
    assert_eq!(port.qos_priority(), 3);
    let boundary = platform
        .boundaries()
        .iter()
        .find(|boundary| boundary.id().as_str() == "noc0")
        .expect("fabric boundary");
    let adapter = boundary.timed_qos().expect("timed adapter").clone();

    let first = DmaRequest::new(0x8000_0000, 100, DmaDirection::Write);
    let second = DmaRequest::new(0x8000_0000, 50, DmaDirection::Read);
    assert_eq!(port.write(&first, &[0u8; 100]).status, DmaStatus::Ok);
    assert_eq!(port.read(&second).0.status, DmaStatus::Ok);

    // The generic path has no TimingCoordinator; advancing the adapter is the
    // caller's time advance (the boot path drives it through the coordinator).
    adapter.advance_ns(u64::MAX).expect("advance");
    assert_eq!(adapter.take_events(), 2);
    let completions = adapter.drain_completions();
    assert_eq!(completions.len(), 2);
    // 10 GB/s, 0 latency: 100 B => 10 ns, 50 B => 5 ns; FIFO serializes.
    assert_eq!(completions[0].id, 0);
    assert_eq!(completions[0].ready_ns, 10);
    assert_eq!(completions[0].transfer_ns, 10);
    assert_eq!(completions[1].start_ns, 10);
    assert_eq!(completions[1].ready_ns, 15);
    assert_eq!(completions[1].transfer_ns, 5);
    assert_eq!(completions[1].queue_delay_ns, 10);
    // The same stream re-plans identically (determinism).
    let second_platform = fabric_qos_platform();
    let second_port = second_platform.dma_ports.get("dev0.dma2").expect("port");
    let second_adapter = second_platform
        .boundaries()
        .iter()
        .find(|boundary| boundary.id().as_str() == "noc0")
        .and_then(|boundary| boundary.timed_qos())
        .expect("adapter")
        .clone();
    assert_eq!(second_port.write(&first, &[0u8; 100]).status, DmaStatus::Ok);
    assert_eq!(second_port.read(&second).0.status, DmaStatus::Ok);
    second_adapter.advance_ns(u64::MAX).expect("advance");
    assert_eq!(second_adapter.drain_completions(), completions);
}
