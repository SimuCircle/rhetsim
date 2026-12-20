use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::BoundaryKind;
use rhetsim_misc_composite_npu::*;

#[test]
fn class_declares_a_passive_child_domain_and_two_ports() {
    let class = composite_npu_class().expect("class");
    assert_eq!(class.kind, KIND);
    assert!(class.caps.contains(UnitCaps::COMPOSITE));
    let composite = class.composite.as_ref().expect("composite desc");
    assert_eq!(composite.ports.len(), 2);
    assert_eq!(composite.ports[0].kind, BoundaryKind::PcieFunction);
    assert_eq!(composite.ports[0].child_view.as_deref(), Some("npu0"));
    assert!(composite.ports[1].declarative);
    let child: serde_json::Value = composite.child_domain.clone();
    assert_eq!(child["execution"], serde_json::json!("passive"));
    assert_eq!(child["units"].as_array().expect("units").len(), 2);
}
