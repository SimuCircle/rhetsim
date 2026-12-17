//! CK conformance suite for the AArch64 CPU component class.

use rhetsim_component::class::ComponentFactory;
use rhetsim_component::rhetsim_core::backend::execution::BackendKind;
use rhetsim_component::rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_component::rhetsim_core::unit::UnitId;
use rhetsim_component::{ComponentBuildCtx, DomainPath};
use rhetsim_component_test::Conformance;
use rhetsim_cpu_arm::arm_cpu_class;

#[test]
fn arm_cpu_conformance() {
    Conformance::new(arm_cpu_class().expect("ARM CPU class"))
        .config(serde_json::json!({"mem_size": 4096}))
        .run()
        .assert_ok();
}

#[test]
fn arm_cpu_class_rejects_invalid_config() {
    let class = arm_cpu_class().expect("ARM CPU class");
    assert!((class.validate_config)(&serde_json::json!({"mem_size": 0})).is_err());
    assert!((class.validate_config)(&serde_json::json!({"unknown": 1})).is_err());

    let ComponentFactory::Unit(factory) = &class.factory else {
        panic!("ARM CPU class is not a unit factory");
    };
    let domain = DomainPath::root();
    let unit_id = UnitId::new("cpu0");
    let config = serde_json::json!({"mem_size": 0});
    let ctx = ComponentBuildCtx {
        id: &unit_id,
        domain: &domain,
        kind: "rhetsim-cpu-arm",
        config: &config,
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: FidelityLevel::Functional,
        manifest_dir: std::path::Path::new("."),
        boot: None,
        mem_bus: None,
        function_reset: None,
        clock: None,
        timeline: None,
        trace_sink: None,
        services: Default::default(),
    };
    let error = match factory(&ctx) {
        Ok(_) => panic!("factory accepts zero memory size"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("mem_size"), "{error}");
}
