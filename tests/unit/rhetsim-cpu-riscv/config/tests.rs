use rhetsim_cpu_riscv::config::*;
use rhetsim_kit::unit::Unit;

#[test]
fn reset_restores_boot_state_without_touching_other_instances() {
    let mut first = RiscvCpuConfig::default()
        .build("cpu0", None, DEFAULT_MEM_BASE)
        .expect("first CPU");
    let mut second = RiscvCpuConfig::default()
        .build("cpu1", None, DEFAULT_MEM_BASE)
        .expect("second CPU");
    first.set_reg(1, 0x55);
    first.set_pc(0x8020_0000);
    second.set_reg(1, 0xAA);
    second.set_pc(0x8040_0000);

    first.reset().expect("reset first CPU");
    assert_eq!(first.reg(1), 0);
    assert_eq!(first.pc(), DEFAULT_MEM_BASE);
    assert_eq!(second.reg(1), 0xAA);
    assert_eq!(second.pc(), 0x8040_0000);
}
