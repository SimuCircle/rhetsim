use rhetsim_kit::registry::*;

#[test]
fn child_path_skips_root_segment() {
    let root = DomainPath::root();
    let dpu = root.child("dpu0");
    assert_eq!(dpu.as_str(), "dpu0");
    assert!(!dpu.is_root());
    assert_eq!(dpu.qualify("uart0").as_str(), "dpu0.uart0");
}

#[test]
fn nested_child_path_concatenates_segments() {
    let sub = DomainPath::root().child("dpu0").child("soc0");
    assert_eq!(sub.as_str(), "dpu0.soc0");
    assert_eq!(sub.qualify("uart0").as_str(), "dpu0.soc0.uart0");
}
