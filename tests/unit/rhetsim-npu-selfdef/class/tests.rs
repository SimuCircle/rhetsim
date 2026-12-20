use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::ComponentCategory;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_npu_selfdef::*;

#[test]
fn npu_class_metadata_and_typed_config() {
    let class = npu_class().expect("NPU class");
    assert_eq!(class.kind, "rhetsim-npu-selfdef");
    assert_eq!(class.category, ComponentCategory::Accelerator);
    assert!(class.caps.contains(UnitCaps::ADDRESSABLE));
    assert_eq!(class.default_fidelity(), FidelityLevel::Functional);
    let registers = class.registers.as_ref().expect("register map");
    assert_eq!(registers.registers.len(), 35);
    assert_eq!(registers.registers[0].name, "VERSION");

    assert!((class.validate_config)(
        &serde_json::json!({"base": 0x1000_1000, "dma_latency_ns": 50})
    )
    .is_ok());
    assert!((class.validate_config)(&serde_json::json!({"unknown": 1})).is_err());
}
