use rhetsim_accel_ai2d::*;
use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;

fn trigger(ai2d: &Ai2d) {
    ai2d.write(REG_CALC_ENABLE_WORD, MemAccessSize::U32, 0x8000_0000)
        .expect("trigger");
}

#[test]
fn trigger_sets_intr_and_clear_resets() {
    let ai2d = Ai2d::new("ai2d0", 0x8040_0C00);
    trigger(&ai2d);
    assert_eq!(
        ai2d.read(REG_INTR_NUM, MemAccessSize::U16).expect("intr"),
        u64::from(INTR_OK)
    );
    assert_eq!(ai2d.jobs(), 1);
    assert_eq!(ai2d.failed_jobs(), 0);
    assert_eq!(ai2d.work().jobs, 1);
    ai2d.write(REG_INTR_CLEAR, MemAccessSize::U32, 1)
        .expect("clear");
    assert_eq!(
        ai2d.read(REG_INTR_CLEAR, MemAccessSize::U32)
            .expect("clear"),
        0
    );
}

#[test]
fn registers_are_byte_addressable() {
    let ai2d = Ai2d::new("ai2d0", 0x8040_0C00);
    ai2d.write(0x00, MemAccessSize::U32, 0x1234_5678)
        .expect("src addr");
    assert_eq!(
        ai2d.read(0x00, MemAccessSize::U32).expect("read"),
        0x1234_5678
    );
    assert_eq!(ai2d.read(0x01, MemAccessSize::U8).expect("byte"), 0x56);
}
