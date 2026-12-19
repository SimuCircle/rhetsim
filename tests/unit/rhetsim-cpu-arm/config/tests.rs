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
