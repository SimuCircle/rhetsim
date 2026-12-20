use rhetsim_intc_plic::*;
use rhetsim_kit::class::ComponentCategory;
use rhetsim_kit::unit::UnitCaps;

#[test]
fn plic_class_metadata_and_typed_config() {
    let class = plic_class().expect("PLIC class");
    assert_eq!(class.kind, "rhetsim-intc-plic");
    assert_eq!(class.category, ComponentCategory::InterruptController);
    assert!(class.caps.contains(UnitCaps::ADDRESSABLE));
    assert!(class.caps.contains(UnitCaps::IRQ_SINK));
    let registers = class.registers.as_ref().expect("register map");
    assert_eq!(registers.registers[0].name, "PRIORITY");
    assert_eq!(registers.arrays.len(), 4);

    assert!((class.validate_config)(
        &serde_json::json!({"num_sources": 223, "num_contexts": 4, "base": 0x0C00_0000})
    )
    .is_ok());
    assert!((class.validate_config)(&serde_json::json!({"num_sources": 0})).is_err());
    assert!((class.validate_config)(&serde_json::json!({"num_sources": 1024})).is_err());
    assert!((class.validate_config)(&serde_json::json!({"num_contexts": 0})).is_err());
    assert!((class.validate_config)(&serde_json::json!({"num_contexts": 15873})).is_err());
    assert!((class.validate_config)(&serde_json::json!({"base": u64::MAX - 8})).is_err());
}
