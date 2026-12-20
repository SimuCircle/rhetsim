use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_mem_dram::*;

#[test]
fn dram_class_metadata_and_typed_config() {
    let class = dram_class().expect("DRAM class");
    assert_eq!(class.kind, "rhetsim-mem-dram");
    assert!(class.caps.contains(UnitCaps::ADDRESSABLE));
    assert_eq!(class.default_fidelity(), FidelityLevel::Functional);
    assert!(
        (class.validate_config)(&serde_json::json!({"size_mb": 64, "base": 0x8000_0000u64}))
            .is_ok()
    );
    assert!((class.validate_config)(&serde_json::json!({"unknown": 1})).is_err());
}
