use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_misc_k230::sysctl::*;

fn write(sysctl: &K230Sysctl, offset: u64, value: u32) {
    sysctl
        .write(offset, MemAccessSize::U32, u64::from(value))
        .unwrap();
}

fn read(sysctl: &K230Sysctl, offset: u64) -> u32 {
    sysctl.read(offset, MemAccessSize::U32).unwrap() as u32
}

#[test]
fn registers_read_back_last_write() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    write(&sysctl, 0x06C, 0x5);
    assert_eq!(read(&sysctl, 0x06C), 0x5);
}

#[test]
fn display_power_state_latches() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    // PM_PWR_EN for disp_domain is 0x9110303c, the state is 0x91103040.
    write(&sysctl, 0x303C, 0x0002_0000 | 2);
    assert_ne!(read(&sysctl, 0x3040) & 2, 0);
}

#[test]
fn power_on_and_off_are_mutually_exclusive() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    write(&sysctl, 0x303C, 0x0003_0002);
    assert_eq!(read(&sysctl, 0x3040), 2);
    write(&sysctl, 0x303C, 0x0003_0001);
    assert_eq!(read(&sysctl, 0x3040), 1);
}

#[test]
fn isp_power_state_latches() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    write(&sysctl, 0x3148, 0x0002_0000 | 2);
    assert_ne!(read(&sysctl, 0x314C) & 2, 0);
}

#[test]
fn repair_status_reports_done() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    // AI domain: repair_en is BIT(4) | BIT(20) at the ctl offset 0x28.
    write(&sysctl, 0x3028, 0x0010_0010);
    assert_eq!(read(&sysctl, 0x3160) & 0x7, 0x7);
}

#[test]
fn pll_lock_status_reports_locked() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    for offset in PLL_LOCK_OFFSETS {
        assert_eq!(read(&sysctl, SYSCTL_BOOT_PAGE + offset) & 1, 1);
    }
}

#[test]
fn pll_defaults_match_the_clock_tree() {
    let sysctl = K230Sysctl::new("sysctl0", 0x9110_0000);
    let rate = |offset: u64| {
        let cfg0 = read(&sysctl, offset);
        let fb = u64::from(cfg0 & 0x1FFF) + 1;
        let nr = u64::from((cfg0 >> 16) & 0x3F) + 1;
        let od = u64::from((cfg0 >> 24) & 0xF) + 1;
        24_000_000u64 * fb / nr / od
    };
    assert_eq!(rate(0x2000), 1_600_000_000);
    assert_eq!(rate(0x2010), 2_376_000_000);
    assert_eq!(rate(0x2020), 2_664_000_000);
    assert_eq!(rate(0x2030), 1_600_000_000);
}
