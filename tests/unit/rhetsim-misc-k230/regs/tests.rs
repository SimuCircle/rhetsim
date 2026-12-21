use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::unit::Unit;
use rhetsim_misc_k230::regs::*;

#[test]
fn zero_window_ignores_writes() {
    let regs = K230Regs::new("vo0", 0x9084_0000, 0x1_0000, false);
    regs.write(0x10, MemAccessSize::U32, 0xDEAD_BEEF).unwrap();
    assert_eq!(regs.read(0x10, MemAccessSize::U32).unwrap(), 0);
    assert_eq!(regs.base(), 0x9084_0000);
    assert_eq!(regs.size(), 0x1_0000);
}

#[test]
fn readback_window_latches_writes() {
    let regs = K230Regs::new("adc0", 0x9140_D000, 0x1000, true);
    regs.write(0x24, MemAccessSize::U32, 0x1234_5678).unwrap();
    assert_eq!(regs.read(0x24, MemAccessSize::U32).unwrap(), 0x1234_5678);
    regs.write(0x24, MemAccessSize::U8, 0xAA).unwrap();
    assert_eq!(regs.read(0x24, MemAccessSize::U32).unwrap(), 0x1234_56AA);
}

#[test]
fn reset_clears_readback_state() {
    let mut regs = K230Regs::new("adc0", 0x9140_D000, 0x1000, true);
    regs.write(0, MemAccessSize::U32, 1).unwrap();
    Unit::reset(&mut regs).unwrap();
    assert_eq!(regs.read(0, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn misc_k230_classes_use_typed_configs() {
    for (class, good, bad) in [
        (
            rhetsim_misc_k230::gpio_class().unwrap(),
            serde_json::json!({"base": 0x9140_B000u64}),
            serde_json::json!({"bass": 0x9140_B000u64}),
        ),
        (
            rhetsim_misc_k230::sysctl_class().unwrap(),
            serde_json::json!({"base": 0x9110_0000u64}),
            serde_json::json!({"bass": 0x9110_0000u64}),
        ),
        (
            rhetsim_misc_k230::regs_class().unwrap(),
            serde_json::json!({"base": 0, "size": 0x1000, "readback": true}),
            serde_json::json!({"size": 0}),
        ),
    ] {
        assert!(class.validate_config_value(&good).is_ok());
        assert!(class.validate_config_value(&bad).is_err());
    }
}
