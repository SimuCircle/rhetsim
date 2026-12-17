//! CK conformance suite for the RISC-V CPU component class.

use rhetsim_component::class::ComponentFactory;
use rhetsim_component::rhetsim_core::backend::execution::BackendKind;
use rhetsim_component::rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_component::rhetsim_core::unit::UnitId;
use rhetsim_component::{ComponentBuildCtx, DomainPath};
use rhetsim_component_test::Conformance;
use rhetsim_cpu_riscv::riscv_cpu_class;

#[test]
fn riscv_cpu_conformance() {
    Conformance::new(riscv_cpu_class().expect("RISC-V CPU class"))
        .config(serde_json::json!({
            "cpu_type": "rhetsim-rv64imac",
            "mem_size": 4096
        }))
        .run()
        .assert_ok();
}

#[test]
fn riscv_cpu_class_rejects_invalid_config() {
    let class = riscv_cpu_class().expect("RISC-V CPU class");
    let error = (class.validate_config)(&serde_json::json!({"cpu_type": "not-a-cpu"}))
        .expect_err("unknown CPU profile must be rejected");
    assert!(error.contains("unknown RISC-V CPU type"), "{error}");
    assert!((class.validate_config)(&serde_json::json!({"mem_size": 0})).is_err());

    let ComponentFactory::Unit(factory) = &class.factory else {
        panic!("RISC-V CPU class is not a unit factory");
    };
    let domain = DomainPath::root();
    let unit_id = UnitId::new("cpu0");
    let config = serde_json::json!({"cpu_type": "not-a-cpu"});
    let ctx = ComponentBuildCtx {
        id: &unit_id,
        domain: &domain,
        kind: "rhetsim-cpu-riscv",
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
        Ok(_) => panic!("factory accepts unknown CPU profile"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("unknown RISC-V CPU type"),
        "{error}"
    );
}
