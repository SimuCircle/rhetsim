//! A5 cross-cutting boundary validation tests.

use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::qos::{QosProfile, QosRequest};
use rhetsim_core::security::MemSecurity;
use rhetsim_kit::{BoundaryCapabilities, ComponentCatalog, ExecutionBinding};
use rhetsim_manifest::{
    load_document_from_str, BoundaryDesc, BoundaryKind, BoundaryOwner, BoundarySideDesc,
    BoundarySideId, BoundarySync, BusDesc, DmaPortDesc, DomainDesc, ExpandedManifest, ExpandedUnit,
    ExternalDomainDesc, ExternalWindowDesc, FabricPortDesc, FabricQosDesc, FabricRouteDesc,
    IrqDomainDesc, IrqRouteDesc, QosArbitration, SecurityDomainDesc, StreamDesc,
    TranslationDomainDesc, TranslationMapDesc, Validator, EXPANDED_SCHEMA_VERSION,
};
use rhetsim_realizer::Realizer;
use std::path::Path;
use std::sync::Arc;

fn unit(id: &str, kind: &str) -> ExpandedUnit {
    ExpandedUnit {
        id: id.to_string(),
        kind: kind.to_string(),
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: None,
        config: serde_json::Value::Null,
        execution: None,
        depends_on: Vec::new(),
    }
}

fn domain(id: &str, parent: Option<&str>, units: Vec<ExpandedUnit>) -> DomainDesc {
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
        buses: Vec::new(),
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

fn sides(a: &str, b: &str) -> Vec<BoundarySideDesc> {
    vec![side(a), side(b)]
}

fn boundary(id: &str, kind: BoundaryKind) -> BoundaryDesc {
    BoundaryDesc {
        id: id.to_string(),
        kind,
        owner: BoundaryOwner::default(),
        sync: BoundarySync::default(),
        declarative: false,
        sides: sides("root", "dev0"),
        ..BoundaryDesc::default()
    }
}

fn expanded(boundaries: Vec<BoundaryDesc>) -> ExpandedManifest {
    ExpandedManifest {
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "cross-cutting".to_string(),
        boot: Default::default(),
        domains: vec![
            domain("root", None, Vec::new()),
            domain("dev0", Some("root"), Vec::new()),
        ],
        boundaries,
        power_grants: Vec::new(),
        profile: None,
    }
}

fn errors(manifest: &ExpandedManifest) -> String {
    Validator::new()
        .validate_expanded(manifest)
        .expect("validate expanded")
        .errors
        .join("; ")
}

#[test]
fn nested_domain_security_world_uses_canonical_path() {
    let mut manifest = expanded(Vec::new());
    manifest.domains = vec![
        domain("root", None, Vec::new()),
        domain("outer", Some("root"), Vec::new()),
        domain("inner", Some("outer"), Vec::new()),
    ];
    let mut security = boundary("sec0", BoundaryKind::SecurityDomain);
    security.sides = sides("root", "inner");
    security.security = Some(SecurityDomainDesc {
        worlds: [MemSecurity::NonSecure, MemSecurity::Secure],
    });
    manifest.boundaries.push(security);
    let platform = Realizer::with_catalog(Arc::new(ComponentCatalog::new()))
        .realize_expanded(&manifest, Path::new(""))
        .expect("realize nested security boundary");
    assert_eq!(
        platform
            .world_map
            .get(&rhetsim_kit::DomainPath::new("outer.inner")),
        Some(&rhetsim_core::security::SecurityWorld::Secure),
        "nested domain security world must not silently fall back to Normal"
    );
}

#[test]
fn fabric_port_routes_validate() {
    let mut fabric = boundary("noc0", BoundaryKind::FabricPort);
    fabric.fabric = Some(FabricPortDesc {
        routes: vec![FabricRouteDesc {
            side: BoundarySideId::A,
            base: 0x1000,
            size: 0x1000,
            target_base: 0,
        }],
        qos: None,
    });
    assert_eq!(errors(&expanded(vec![fabric])), "");
}

fn fabric_with_qos(qos: FabricQosDesc) -> BoundaryDesc {
    let mut fabric = boundary("noc0", BoundaryKind::FabricPort);
    fabric.fabric = Some(FabricPortDesc {
        routes: vec![FabricRouteDesc {
            side: BoundarySideId::A,
            base: 0x1000,
            size: 0x1000,
            target_base: 0,
        }],
        qos: Some(qos),
    });
    fabric
}

#[test]
fn fabric_qos_profile_maps_and_validates() {
    let qos = FabricQosDesc {
        bandwidth_gbps: Some(8),
        latency_ns: Some(120),
        class: Some("best-effort".to_string()),
        queue_depth: Some(4),
        arbitration: Some(QosArbitration::StrictPriority),
    };
    assert_eq!(
        qos.qos_profile(),
        QosProfile::new(8, 120, 4, QosArbitration::StrictPriority)
    );
    let manifest = expanded(vec![fabric_with_qos(qos)]);
    assert_eq!(errors(&manifest), "");

    let zero_bandwidth = FabricQosDesc {
        bandwidth_gbps: Some(0),
        ..FabricQosDesc::default()
    };
    let report = errors(&expanded(vec![fabric_with_qos(zero_bandwidth)]));
    assert!(
        report.contains("bandwidth_gbps must be non-zero"),
        "{report}"
    );

    let zero_queue = FabricQosDesc {
        queue_depth: Some(0),
        ..FabricQosDesc::default()
    };
    let report = errors(&expanded(vec![fabric_with_qos(zero_queue)]));
    assert!(report.contains("queue_depth must be non-zero"), "{report}");

    let empty_class = FabricQosDesc {
        class: Some("  ".to_string()),
        ..FabricQosDesc::default()
    };
    let report = errors(&expanded(vec![fabric_with_qos(empty_class)]));
    assert!(report.contains("class must not be empty"), "{report}");
}

#[test]
fn fabric_qos_manifest_fields_parse() {
    let text = r#"
schema_version = 2
name = "fabric-qos"

[[domains]]
id = "root"

[[domains]]
id = "dev0"
parent = "root"
execution = "passive"

[[boundaries]]
id = "noc0"
kind = "fabric_port"

[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0

[[boundaries.sides]]
domain = "dev0"
window_base = 0
window_size = 0

[boundaries.fabric]
routes = [
  { side = "a", base = 0x1000, size = 0x1000, target_base = 0 },
]

[boundaries.fabric.qos]
bandwidth_gbps = 8
latency_ns = 120
class = "best-effort"
queue_depth = 4
arbitration = "strict_priority"
"#;
    let loaded = load_document_from_str(text).expect("load fabric qos manifest");
    let manifest = loaded.document.to_expanded().expect("expand");
    let qos = manifest.boundaries[0]
        .fabric
        .as_ref()
        .and_then(|fabric| fabric.qos.as_ref())
        .expect("fabric qos");
    assert_eq!(
        qos.qos_profile(),
        QosProfile::new(8, 120, 4, QosArbitration::StrictPriority)
    );
    assert_eq!(errors(&manifest), "");
}

#[test]
fn fabric_qos_reaches_boundary_runtime_contract() {
    let qos = FabricQosDesc {
        bandwidth_gbps: Some(8),
        latency_ns: Some(120),
        class: Some("best-effort".to_string()),
        queue_depth: Some(2),
        arbitration: Some(QosArbitration::StrictPriority),
    };
    let manifest = expanded(vec![fabric_with_qos(qos)]);
    let platform = Realizer::with_catalog(Arc::new(ComponentCatalog::new()))
        .realize_expanded(&manifest, Path::new(""))
        .expect("realize fabric boundary");
    let boundary = platform.boundary("noc0").expect("noc0 boundary");
    assert!(boundary.capabilities().contains(BoundaryCapabilities::QOS));
    assert_eq!(
        boundary.qos_profile(),
        Some(QosProfile::new(8, 120, 2, QosArbitration::StrictPriority))
    );
    assert_eq!(boundary.qos_class(), Some("best-effort"));
    assert_eq!(
        boundary.timed_qos().expect("timed adapter").traffic_class(),
        Some("best-effort")
    );
    let completions = boundary
        .qos_plan(&[QosRequest::new(1, 64, 0)])
        .expect("plan qos request");
    assert_eq!(completions[0].ready_ns, 128);
}

#[test]
fn translation_domain_streams_and_mappings_validate() {
    let mut translation = boundary("smmu0", BoundaryKind::TranslationDomain);
    translation.translation = Some(TranslationDomainDesc {
        streams: vec![StreamDesc {
            id: 0x100,
            domain: Some("dev0".to_string()),
        }],
        mappings: vec![TranslationMapDesc {
            stream: 0x100,
            iova_start: 0x1000,
            iova_end: 0x2000,
            pa_start: 0x8000_0000,
            perms: Default::default(),
        }],
        default_domain: None,
        ats: true,
        pri: false,
    });
    assert_eq!(errors(&expanded(vec![translation])), "");

    let mut bad = boundary("smmu0", BoundaryKind::TranslationDomain);
    bad.translation = Some(TranslationDomainDesc {
        streams: Vec::new(),
        mappings: vec![TranslationMapDesc {
            stream: 0x100,
            iova_start: 0x1000,
            iova_end: 0x2000,
            pa_start: 0x8000_0000,
            perms: Default::default(),
        }],
        default_domain: None,
        ats: false,
        pri: false,
    });
    assert!(errors(&expanded(vec![bad])).contains("mapping stream"));
}

#[test]
fn irq_domain_routes_validate() {
    let mut irq = boundary("its0", BoundaryKind::IrqDomain);
    irq.irq_domain = Some(IrqDomainDesc {
        intid_base: 8192,
        vectors: 32,
        its: true,
        vgic: false,
        routes: vec![IrqRouteDesc {
            stream: 7,
            vector: 3,
            intid: 8195,
            irq_sink: None,
        }],
    });
    assert_eq!(errors(&expanded(vec![irq])), "");

    let mut bad = boundary("its0", BoundaryKind::IrqDomain);
    bad.irq_domain = Some(IrqDomainDesc {
        intid_base: 8192,
        vectors: 32,
        its: false,
        vgic: false,
        routes: vec![IrqRouteDesc {
            stream: 7,
            vector: 40,
            intid: 8195,
            irq_sink: None,
        }],
    });
    assert!(errors(&expanded(vec![bad])).contains("outside the declared range"));
}

#[test]
fn irq_domain_route_sink_must_name_a_side_a_unit() {
    let mut irq = boundary("its0", BoundaryKind::IrqDomain);
    irq.irq_domain = Some(IrqDomainDesc {
        intid_base: 8192,
        vectors: 32,
        its: false,
        vgic: false,
        routes: vec![IrqRouteDesc {
            stream: 7,
            vector: 3,
            intid: 8195,
            irq_sink: Some("plic0".to_string()),
        }],
    });
    let report = errors(&expanded(vec![irq.clone()]));
    assert!(
        report.contains("not a unit in side a domain"),
        "unexpected report: {report}"
    );

    let mut manifest = expanded(vec![irq]);
    manifest.domains[0].units.push(unit("plic0", "test-sink"));
    assert_eq!(errors(&manifest), "");
}

#[test]
fn security_domain_requires_a_block() {
    let security = boundary("sec0", BoundaryKind::SecurityDomain);
    assert!(errors(&expanded(vec![security])).contains("requires a security block"));

    let mut security = boundary("sec0", BoundaryKind::SecurityDomain);
    security.security = Some(SecurityDomainDesc {
        worlds: [MemSecurity::Secure, MemSecurity::NonSecure],
    });
    assert_eq!(errors(&expanded(vec![security])), "");
}

#[test]
fn blocks_must_match_the_boundary_kind() {
    let mut channel = boundary("mbox0", BoundaryKind::Channel);
    channel.declarative = true;
    channel.fabric = Some(FabricPortDesc::default());
    assert!(errors(&expanded(vec![channel])).contains("not valid for kind 'channel'"));
}

#[test]
fn composite_owner_unit_must_parent_the_other_side() {
    let mut manifest = expanded(Vec::new());
    manifest.domains = vec![
        domain("root", None, vec![unit("accel0", "test-composite")]),
        domain("mid", Some("root"), Vec::new()),
        domain("leaf", Some("mid"), Vec::new()),
    ];
    let mut pcie = BoundaryDesc {
        id: "accel0.pf".to_string(),
        kind: BoundaryKind::PcieFunction,
        owner: BoundaryOwner::Composite,
        owner_unit: Some("accel0".to_string()),
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![
            BoundarySideDesc {
                domain: "root".to_string(),
                view: Some("accel0".to_string()),
                bus: None,
                window_base: 0,
                window_size: 0,
                irq: None,
                irq_sink: None,
            },
            BoundarySideDesc {
                domain: "leaf".to_string(),
                view: Some("npu0".to_string()),
                bus: None,
                window_base: 0,
                window_size: 0,
                irq: None,
                irq_sink: None,
            },
        ],
        ..BoundaryDesc::default()
    };
    manifest.domains[2].units.push(unit("npu0", "test-npu"));
    manifest.boundaries.push(pcie.clone());
    let text = errors(&manifest);
    assert!(text.contains("direct child"), "{text}");

    pcie.sides[1].domain = "mid".to_string();
    manifest.boundaries[0] = pcie;
    manifest.domains[1].units.push(unit("npu0", "test-npu"));
    manifest.domains[2].units.clear();
    assert_eq!(errors(&manifest), "");
}

#[test]
fn dma_ports_require_exactly_one_translation_mode() {
    let mut translation = boundary("smmu0", BoundaryKind::TranslationDomain);
    translation.translation = Some(TranslationDomainDesc {
        streams: vec![StreamDesc {
            id: 0x100,
            domain: None,
        }],
        mappings: Vec::new(),
        default_domain: None,
        ats: false,
        pri: false,
    });
    translation.dma_ports = vec![DmaPortDesc {
        id: "smmu0.dma0".to_string(),
        requester_side: BoundarySideId::B,
        target_side: BoundarySideId::A,
        stream_id: 0x100,
        target_bus: None,
        translation: None,
        identity: true,
        priority: None,
    }];
    let mut manifest = expanded(vec![translation.clone()]);
    manifest.domains[0].buses.push(BusDesc::Mem {
        id: "sys".to_string(),
        overlap: false,
        initiators: Vec::new(),
        targets: Vec::new(),
    });
    assert_eq!(errors(&manifest), "");

    let mut bad = translation;
    bad.dma_ports[0].identity = false;
    manifest.boundaries[0] = bad;
    assert!(errors(&manifest).contains("exactly one"));
}

#[test]
fn viewless_boundaries_reject_side_views() {
    let mut fabric = boundary("noc0", BoundaryKind::FabricPort);
    fabric.sides[0].view = Some("bad-view".to_string());
    let report = errors(&expanded(vec![fabric]));
    assert!(
        report.contains("viewless boundaries do not take side view 'bad-view'"),
        "{report}"
    );

    let mut external = boundary("ext0", BoundaryKind::ExternalDomain);
    external.sides[0].view = Some("bad-view".to_string());
    external.external = Some(ExternalDomainDesc {
        adapter: "test_double".to_string(),
        ..Default::default()
    });
    let report = errors(&expanded(vec![external]));
    assert!(report.contains("external_domain is viewless"), "{report}");
}

#[test]
fn external_window_generated_views_join_conflict_checks() {
    let mut manifest = expanded(Vec::new());
    manifest.domains[0] = domain("root", None, vec![unit("ext0__extwin0", "test-dummy")]);
    manifest.domains[0].buses.push(BusDesc::Mem {
        id: "root-sys".to_string(),
        overlap: false,
        initiators: Vec::new(),
        targets: Vec::new(),
    });
    let mut external = boundary("ext0", BoundaryKind::ExternalDomain);
    external.external = Some(ExternalDomainDesc {
        adapter: "test_double".to_string(),
        windows: vec![ExternalWindowDesc {
            side: BoundarySideId::A,
            base: 0x1000,
            size: 0x1000,
            target_base: 0,
        }],
        ..Default::default()
    });
    manifest.boundaries.push(external);
    let report = errors(&manifest);
    assert!(
        report.contains("generated view 'ext0__extwin0' collides with a unit"),
        "{report}"
    );
}
