use rhetsim_cpu_arm::config::*;
use rhetsim_kit::unit::Unit;

#[test]
fn reset_restores_boot_state_without_touching_other_instances() {
    let mut first = ArmCpuConfig::default()
        .build("cpu0", None, DEFAULT_MEM_BASE)
        .expect("first CPU");
    let mut second = ArmCpuConfig::default()
        .build("cpu1", None, DEFAULT_MEM_BASE)
        .expect("second CPU");
    first.set_pc(0x8020_0000);
    second.set_pc(0x8040_0000);

    first.reset().expect("reset first CPU");
    assert_eq!(first.pc(), DEFAULT_MEM_BASE);
    assert_eq!(second.pc(), 0x8040_0000);
}

#[test]
fn config_selects_arm_profiles_and_validates_spin_table() {
    let parsed = ArmCpuConfig::from_json(&serde_json::json!({
        "cpu": "cortex-a72",
        "enable_method": "spin-table",
        "spin_table_addr": 0x80001000u64,
    }))
    .expect("valid config");
    assert_eq!(
        parsed.resolved_compatible().expect("compatible"),
        "arm,cortex-a72"
    );
    assert_eq!(parsed.resolved_enable_method(), "spin-table");
    assert_eq!(parsed.resolved_spin_table_addr(0x8000_0000), 0x8000_1000);

    let unknown = ArmCpuConfig::from_json(&serde_json::json!({"cpu": "pentium"}))
        .expect_err("unknown profile");
    assert!(unknown.contains("pentium"), "{unknown}");
    let method = ArmCpuConfig::from_json(&serde_json::json!({"enable_method": "hvc"}))
        .expect_err("unknown enable method");
    assert!(method.contains("spin-table"), "{method}");
    let alignment = ArmCpuConfig::from_json(&serde_json::json!({"spin_table_addr": 0x1004u64}))
        .expect_err("misaligned mailbox");
    assert!(alignment.contains("8-byte aligned"), "{alignment}");
}
