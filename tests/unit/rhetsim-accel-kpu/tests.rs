use rhetsim_accel_kpu::*;
use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn reset_is_idle() {
    let kpu = Kpu::new("kpu0", 0x8040_0000);
    let status = kpu.read(REG_STATUS, MemAccessSize::U64).expect("status");
    assert_eq!((status >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_eq!(status & STATUS_INTR, 0);
}

#[test]
fn ctrl_write_mask_and_status_image() {
    let kpu = Kpu::new("kpu0", 0x8040_0000);
    kpu.write(REG_START_PC, MemAccessSize::U32, 0x1000)
        .expect("start pc");
    kpu.write(REG_END_PC, MemAccessSize::U32, 0x2000)
        .expect("end pc");
    // Enable with a 64-bit value+mask write, as the runtime does.
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0009_0000_0009)
        .expect("ctrl");
    let status = kpu.read(REG_STATUS, MemAccessSize::U64).expect("status");
    assert_eq!((status >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_ne!(status & STATUS_INTR, 0, "completion interrupt pending");
    assert_eq!(kpu.last_pc_range(), (0x1000, 0x2000));
    assert_eq!(kpu.jobs(), 1);
    // Driver ack clears the interrupt.
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0004_0000_0004)
        .expect("ack");
    let status = kpu.read(REG_STATUS, MemAccessSize::U64).expect("status");
    assert_eq!(status & STATUS_INTR, 0);
}
