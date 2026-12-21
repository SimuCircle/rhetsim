//! A5.3 — component-declared composite expansion tests.

use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitCaps, UnitId};
use rhetsim_kit::{
    BoundaryKind as KitBoundaryKind, ComponentCatalog, ComponentCategory, ComponentClass,
    CompositeClassDesc, CompositePortDesc, ExecutionBinding, ModelDesc, ModelGuarantees,
};
use rhetsim_manifest::{
    expand_composites, BoundaryKind, BoundaryOwner, BusDesc, DomainDesc, ExpandedManifest,
    ExpandedUnit, EXPANDED_SCHEMA_VERSION,
};
use rhetsim_realizer::Realizer;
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

fn manifest() -> ExpandedManifest {
    ExpandedManifest {
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "composite".to_string(),
        boot: Default::default(),
        domains: vec![DomainDesc {
            id: "root".to_string(),
            parent: None,
            execution: ExecutionBinding::Inherit,
            always_on: false,
            boot: None,
            units: vec![unit("accel0", "rhetsim-misc-composite-npu")],
            buses: Vec::new(),
            initial_power: Default::default(),
            wake: Vec::new(),
            shared_devices: None,
            clock: None,
        }],
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
    }
}

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    for class in [
        rhetsim_misc_composite_npu::composite_npu_class().expect("composite class"),
        rhetsim_npu_selfdef::npu_class().expect("npu class"),
        rhetsim_mem_sram::sram_class().expect("sram class"),
    ] {
        catalog.insert(class).expect("insert class");
    }
    catalog
}

#[test]
fn expands_a_composite_into_a_child_domain_and_owned_ports() {
    let expanded = expand_composites(&manifest(), &catalog()).expect("expand composites");
    assert_eq!(expanded.domains.len(), 2, "root + accel0");
    let child = expanded
        .domains
        .iter()
        .find(|domain| domain.id == "accel0")
        .expect("child domain");
    assert_eq!(child.parent.as_deref(), Some("root"));
    assert_eq!(child.execution, ExecutionBinding::Passive);
    let ids: Vec<_> = child.units.iter().map(|unit| unit.id.as_str()).collect();
    assert_eq!(ids, vec!["npu0", "sram0"]);
    assert!(matches!(child.buses.as_slice(), [BusDesc::Mem { id, .. }] if id == "npu-bus"));

    assert_eq!(expanded.boundaries.len(), 2);
    let pf = expanded
        .boundaries
        .iter()
        .find(|boundary| boundary.id == "accel0.pf")
        .expect("pcie port");
    assert_eq!(pf.kind, BoundaryKind::PcieFunction);
    assert_eq!(pf.owner, BoundaryOwner::Composite);
    assert_eq!(pf.owner_unit.as_deref(), Some("accel0"));
    assert_eq!(pf.sides[0].domain, "root");
    assert_eq!(pf.sides[0].view.as_deref(), Some("accel0"));
    assert_eq!(pf.sides[1].domain, "accel0");
    assert_eq!(pf.sides[1].view.as_deref(), Some("npu0"));
    let mbox = expanded
        .boundaries
        .iter()
        .find(|boundary| boundary.id == "accel0.mbox")
        .expect("management port");
    assert_eq!(mbox.kind, BoundaryKind::Channel);
    assert!(mbox.declarative);
}

#[test]
fn expands_dpu_endpoint_into_child_domain_and_pcie_port() {
    let mut catalog = ComponentCatalog::new();
    for class in [
        rhetsim_dpu_sapphire::dpu_class().expect("DPU class"),
        rhetsim_dpu_sapphire::dpu_soc_class().expect("DPU child class"),
    ] {
        catalog.insert(class).expect("insert class");
    }
    let mut dpu_unit = unit("dpu", "rhetsim-dpu-sapphire");
    dpu_unit.config = serde_json::json!({"host": "cpu0"});
    let manifest = ExpandedManifest {
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "dpu".to_string(),
        boot: Default::default(),
        domains: vec![DomainDesc {
            id: "root".to_string(),
            parent: None,
            execution: ExecutionBinding::Local(rhetsim_kit::ExecutionScopeKind::HostDriven),
            always_on: false,
            boot: None,
            units: vec![dpu_unit],
            buses: Vec::new(),
            initial_power: Default::default(),
            wake: Vec::new(),
            shared_devices: None,
            clock: None,
        }],
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
    };
    let expanded = expand_composites(&manifest, &catalog).expect("expand DPU");
    let child = expanded
        .domains
        .iter()
        .find(|domain| domain.id == "dpu")
        .expect("child domain");
    assert_eq!(child.parent.as_deref(), Some("root"));
    assert_eq!(
        child.execution,
        ExecutionBinding::Local(rhetsim_kit::ExecutionScopeKind::FreeRunning)
    );
    let ids: Vec<(&str, &str)> = child
        .units
        .iter()
        .map(|unit| (unit.id.as_str(), unit.kind.as_str()))
        .collect();
    assert!(
        ids.contains(&("soc0", "rhetsim-dpu-sapphire-soc")),
        "{ids:?}"
    );
    assert!(
        ids.contains(&("service0", "rhetsim-dpu-sapphire-service")),
        "{ids:?}"
    );
    for hart in 0..4 {
        assert!(
            ids.contains(&(format!("cpu{hart}").as_str(), "rhetsim-cpu-riscv")),
            "{ids:?}"
        );
    }
    assert!(ids.contains(&("dram0", "rhetsim-mem-dram")), "{ids:?}");
    assert!(ids.contains(&("clint0", "rhetsim-intc-clint")), "{ids:?}");
    assert!(ids.contains(&("plic0", "rhetsim-intc-plic")), "{ids:?}");
    assert!(ids.contains(&("uart0", "rhetsim-io-uart")), "{ids:?}");
    assert!(
        ids.contains(&("virtio_sram0", "rhetsim-mem-sram")),
        "{ids:?}"
    );
    assert_eq!(expanded.boundaries.len(), 1);
    let pf = &expanded.boundaries[0];
    assert_eq!(pf.id, "dpu.pf");
    assert_eq!(pf.kind, BoundaryKind::PcieFunction);
    assert_eq!(pf.owner, BoundaryOwner::Composite);
    assert_eq!(pf.owner_unit.as_deref(), Some("dpu"));
    assert_eq!(pf.sides[0].domain, "root");
    assert_eq!(pf.sides[0].view.as_deref(), Some("dpu"));
    assert_eq!(pf.sides[1].domain, "dpu");
    assert_eq!(pf.sides[1].view.as_deref(), Some("soc0"));
}

#[test]
fn expansion_is_idempotent_over_already_expanded_input() {
    let expanded = expand_composites(&manifest(), &catalog()).expect("expand");
    // Re-expanding an already-expanded document skips the existing child
    // domains instead of failing (boot documents are expanded before the
    // realizer runs its own expansion pass).
    let again = expand_composites(&expanded, &catalog()).expect("double expansion is a no-op");
    assert_eq!(again.domains.len(), expanded.domains.len());
    assert_eq!(again.boundaries.len(), expanded.boundaries.len());
}

#[test]
fn realize_expanded_expands_composites_implicitly() {
    let realizer = Realizer::with_catalog(Arc::new(catalog()));
    let platform = realizer
        .realize_expanded(&manifest(), std::path::Path::new("."))
        .expect("realize");
    assert!(platform
        .domain(&rhetsim_kit::DomainPath::new("accel0"))
        .is_some());
    assert!(platform
        .domain(&rhetsim_kit::DomainPath::new("accel0"))
        .expect("child")
        .units
        .get(&rhetsim_core::unit::UnitId::new("accel0.npu0"))
        .is_some());
    assert!(platform
        .boundaries
        .iter()
        .any(|boundary| boundary.id().as_str() == "accel0.pf"));
    assert!(platform
        .boundaries
        .iter()
        .any(|boundary| boundary.id().as_str() == "accel0.mbox"));
    assert_eq!(platform.expanded.domains.len(), 2);
}

struct WindowOwner {
    id: UnitId,
}

impl Unit for WindowOwner {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-window-composite"
    }
}

unit_capabilities! {
    WindowOwner {
        composite,
    }
}

fn window_composite_class() -> ComponentClass {
    ComponentClass::builder("test-window-composite", ComponentCategory::Misc)
        .explicit_caps(UnitCaps::COMPOSITE)
        .models(&[ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )
        .guarantees(ModelGuarantees::FUNCTIONAL)])
        .composite(CompositeClassDesc {
            child_domain: serde_json::json!({
                "units": [{
                    "id": "view0",
                    "kind": "rhetsim-mem-sram",
                    "config": { "base": 0u64, "size": 4096u64 }
                }]
            }),
            child_domain_factory: None,
            ports: vec![CompositePortDesc {
                suffix: "pf".to_string(),
                kind: KitBoundaryKind::PcieFunction,
                declarative: false,
                window_base: 0x2000_0000,
                window_size: 0x2000,
                child_view: Some("view0".to_string()),
            }],
        })
        .unit_factory(|ctx| Ok(Box::new(WindowOwner { id: ctx.id.clone() })))
        .build()
        .expect("window composite class")
}

#[test]
fn composite_port_window_propagates_to_both_sides() {
    let mut catalog = catalog();
    catalog
        .insert(window_composite_class())
        .expect("insert window composite class");
    let mut manifest = manifest();
    manifest.domains[0].units[0].kind = "test-window-composite".to_string();
    let expanded = expand_composites(&manifest, &catalog).expect("expand window composite");
    let boundary = expanded
        .boundaries
        .iter()
        .find(|boundary| boundary.kind == BoundaryKind::PcieFunction)
        .expect("pcie boundary");
    assert_eq!(boundary.sides.len(), 2);
    for side in &boundary.sides {
        assert_eq!(side.window_base, 0x2000_0000);
        assert_eq!(side.window_size, 0x2000);
    }
    let child = expanded
        .domains
        .iter()
        .find(|domain| domain.id == "accel0")
        .expect("child domain");
    assert_eq!(child.units[0].id, "view0");
}

struct CompositeOwner {
    id: UnitId,
    kind: &'static str,
}

impl Unit for CompositeOwner {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }
}

unit_capabilities! {
    CompositeOwner {
        composite,
    }
}

fn nested_inner_class() -> ComponentClass {
    ComponentClass::builder("test-nested-inner", ComponentCategory::Misc)
        .explicit_caps(UnitCaps::COMPOSITE)
        .models(&[ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )
        .guarantees(ModelGuarantees::FUNCTIONAL)])
        .composite(CompositeClassDesc {
            child_domain: serde_json::json!({
                "units": [{
                    "id": "view0",
                    "kind": "rhetsim-mem-sram",
                    "config": { "base": 0u64, "size": 4096u64 }
                }]
            }),
            child_domain_factory: None,
            ports: vec![CompositePortDesc {
                suffix: "mbox".to_string(),
                kind: KitBoundaryKind::Channel,
                declarative: true,
                window_base: 0,
                window_size: 0,
                child_view: None,
            }],
        })
        .unit_factory(|ctx| {
            Ok(Box::new(CompositeOwner {
                id: ctx.id.clone(),
                kind: "test-nested-inner",
            }))
        })
        .build()
        .expect("nested inner class")
}

fn nested_outer_class() -> ComponentClass {
    ComponentClass::builder("test-nested-outer", ComponentCategory::Misc)
        .explicit_caps(UnitCaps::COMPOSITE)
        .models(&[ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )
        .guarantees(ModelGuarantees::FUNCTIONAL)])
        .composite(CompositeClassDesc {
            child_domain: serde_json::json!({
                "units": [{ "id": "mid", "kind": "test-nested-inner" }]
            }),
            child_domain_factory: None,
            ports: Vec::new(),
        })
        .unit_factory(|ctx| {
            Ok(Box::new(CompositeOwner {
                id: ctx.id.clone(),
                kind: "test-nested-outer",
            }))
        })
        .build()
        .expect("nested outer class")
}

fn recursive_composite_class() -> ComponentClass {
    ComponentClass::builder("test-recursive-composite", ComponentCategory::Misc)
        .explicit_caps(UnitCaps::COMPOSITE)
        .models(&[ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )
        .guarantees(ModelGuarantees::FUNCTIONAL)])
        .composite(CompositeClassDesc {
            child_domain: serde_json::json!({
                "units": [{ "id": "next", "kind": "test-recursive-composite" }]
            }),
            child_domain_factory: None,
            ports: Vec::new(),
        })
        .unit_factory(|ctx| {
            Ok(Box::new(CompositeOwner {
                id: ctx.id.clone(),
                kind: "test-recursive-composite",
            }))
        })
        .build()
        .expect("recursive composite class")
}

#[test]
fn expands_nested_composites_to_fixed_point_with_single_segment_ids() {
    let mut catalog = catalog();
    catalog
        .insert(nested_inner_class())
        .expect("insert nested inner class");
    catalog
        .insert(nested_outer_class())
        .expect("insert nested outer class");
    let mut manifest = manifest();
    manifest.domains[0].units[0] = unit("outer0", "test-nested-outer");
    let expanded = expand_composites(&manifest, &catalog).expect("expand nested composites");
    let ids: Vec<&str> = expanded
        .domains
        .iter()
        .map(|domain| domain.id.as_str())
        .collect();
    assert_eq!(ids, vec!["root", "outer0", "outer0-mid"]);
    let nested = expanded
        .domains
        .iter()
        .find(|domain| domain.id == "outer0-mid")
        .expect("nested child");
    assert_eq!(nested.parent.as_deref(), Some("outer0"));
    assert!(expanded
        .boundaries
        .iter()
        .any(|boundary| boundary.id == "outer0-mid.mbox"));
    for domain in &expanded.domains {
        assert!(
            domain.id == "root" || !domain.id.contains('.'),
            "domain id '{}' must be a single segment",
            domain.id
        );
    }
    let report = rhetsim_manifest::Validator::new()
        .validate_expanded_with_catalog(&expanded, &catalog)
        .expect("validate expanded");
    assert!(report.is_ok(), "{:?}", report.errors);

    let again = expand_composites(&expanded, &catalog).expect("idempotent nested expansion");
    assert_eq!(again.domains.len(), expanded.domains.len());
    assert_eq!(again.boundaries.len(), expanded.boundaries.len());
}

#[test]
fn recursive_composite_template_is_rejected_at_depth_limit() {
    let mut catalog = catalog();
    catalog
        .insert(recursive_composite_class())
        .expect("insert recursive class");
    let mut manifest = manifest();
    manifest.domains[0].units[0] = unit("loop0", "test-recursive-composite");
    let error = expand_composites(&manifest, &catalog)
        .expect_err("recursive composite expansion must fail")
        .to_string();
    assert!(error.contains("maximum depth"), "{error}");
}
