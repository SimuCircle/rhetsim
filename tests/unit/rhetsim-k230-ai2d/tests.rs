use rhetsim_core::mem::MemTarget;
use rhetsim_k230_ai2d::*;
use rhetsim_kit::mem::MemAccessSize;

fn valid_words() -> [u32; 36] {
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1010;
    w[2] = 0x1020;
    w[3] = 0x1030;
    w[4] = 0x2000;
    w[5] = 0x2004;
    w[6] = 0x2008;
    w[7] = 0x200c;
    w[8] = 4 | (4 << 16);
    w[10] = 2 | (2 << 16);
    w[12] = 2048.0f32.to_bits();
    w[15] = 2048.0f32.to_bits();
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[31] = 2 | (2 << 16);
    w[34] = 0;
    w[35] = 0x8000_0000;
    w
}

fn write_words(ai2d: &Ai2d, words: &[u32; 36]) {
    for (index, word) in words.iter().enumerate() {
        ai2d.write(index as u64 * 4, MemAccessSize::U32, u64::from(*word))
            .expect("config word");
    }
}

#[test]
fn trigger_sets_intr_and_clear_resets() {
    let ai2d = Ai2d::new("ai2d0", 0x8040_0C00);
    write_words(&ai2d, &valid_words());
    assert_eq!(
        ai2d.read(REG_INTR_NUM, MemAccessSize::U16).expect("intr"),
        u64::from(INTR_OK)
    );
    assert_eq!(ai2d.jobs(), 1);
    assert_eq!(ai2d.failed_jobs(), 0);
    assert_eq!(ai2d.work().jobs, 1);
    assert_eq!(ai2d.work().output_pixels, 8);
    assert_eq!(ai2d.work().taps, 32);
    ai2d.write(REG_INTR_CLEAR, MemAccessSize::U32, 1)
        .expect("clear");
    assert_eq!(
        ai2d.read(REG_INTR_CLEAR, MemAccessSize::U32)
            .expect("clear"),
        0
    );
}

#[test]
fn empty_window_without_bus_fails_like_the_performance_model() {
    let ai2d = Ai2d::new("ai2d0", 0x8040_0C00);
    ai2d.write(REG_CALC_ENABLE_WORD, MemAccessSize::U32, 0x8000_0000)
        .expect("trigger");
    assert_eq!(ai2d.jobs(), 0);
    assert_eq!(ai2d.failed_jobs(), 1);
    assert_eq!(ai2d.work().jobs, 0);
    assert_eq!(
        ai2d.read(REG_INTR_NUM, MemAccessSize::U16).expect("intr"),
        u64::from(INTR_EXCEPTION)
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
