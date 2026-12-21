use rhetsim_core::mem::MemTarget;
use rhetsim_io_rng::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn data_register_changes_on_every_read() {
    let rng = Rng::new("trng0", 0x9121_3000u64);
    let first = rng.read(TRNG_DATA_OFFSET, MemAccessSize::U32).unwrap();
    let second = rng.read(TRNG_DATA_OFFSET, MemAccessSize::U32).unwrap();
    assert_ne!(first, second);
    assert!(first <= u32::MAX as u64);
}

#[test]
fn other_registers_read_as_zero() {
    let rng = Rng::new("trng0", 0x9121_3000u64);
    assert_eq!(rng.read(0, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn class_typed_config_rejects_unknown_fields() {
    let class = rng_class().unwrap();
    assert!(class
        .validate_config_value(&serde_json::json!({"base": 0x9121_3000u64}))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"bass": 0x9121_3000u64}))
        .is_err());
}
