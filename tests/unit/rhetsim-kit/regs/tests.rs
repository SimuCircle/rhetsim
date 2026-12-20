use rhetsim_core::mem::MemAccessSize;
use rhetsim_kit::regs::*;

rhetsim_kit::regs! {
    pub mod test_regs {
        CTRL = 0x00, u32, rw, 0x0;
        STATUS = 0x04, u32, ro, 0x60, special;
        IRQ = 0x08, u32, w1c, 0x0;
        QUEUE = 0x0c, u32, rw, 0x10, preserve;
    }
}

fn bank() -> RegisterBank {
    RegisterBank::new(test_regs::REGS)
}

#[test]
fn reset_and_access_policies_match_the_spec() {
    let mut bank = bank();
    let status = bank.index_of(test_regs::STATUS).expect("status");
    let queue = bank.index_of(test_regs::QUEUE).expect("queue");
    assert_eq!(bank.get(status), 0x60);
    let denied = bank
        .write_at(test_regs::STATUS, MemAccessSize::U32, 0)
        .expect("ro write");
    assert!(denied.denied);
    bank.set_strict(true);
    assert!(bank
        .write_at(test_regs::STATUS, MemAccessSize::U32, 0)
        .is_err());

    bank.write_at(test_regs::CTRL, MemAccessSize::U32, 0x1234)
        .expect("ctrl write");
    assert_eq!(bank.get_at(test_regs::CTRL), Some(0x1234));
    bank.set(queue, 0x40);
    bank.reset();
    assert_eq!(bank.get_at(test_regs::CTRL), Some(0));
    assert_eq!(bank.get_at(test_regs::QUEUE), Some(0x40));
}

#[test]
fn w1c_and_sub_word_writes() {
    let mut bank = bank();
    let irq = bank.index_of(test_regs::IRQ).expect("irq");
    bank.set(irq, 0xf);
    bank.write_at(test_regs::IRQ, MemAccessSize::U32, 0x5)
        .expect("clear irq bits");
    assert_eq!(bank.get_at(test_regs::IRQ), Some(0xa));

    bank.write_at(test_regs::CTRL, MemAccessSize::U8, 0x11)
        .expect("low byte");
    bank.write_at(test_regs::CTRL + 1, MemAccessSize::U8, 0x22)
        .expect("high byte");
    assert_eq!(bank.get_at(test_regs::CTRL), Some(0x2211));
    assert_eq!(
        bank.read_at(test_regs::CTRL + 1, MemAccessSize::U8)
            .expect("high byte read"),
        0x22
    );
}

#[test]
fn describe_lists_the_registers() {
    let bank = bank();
    let map = bank.describe();
    assert_eq!(map.registers.len(), 4);
    assert_eq!(map.registers[0].name, "CTRL");
    assert_eq!(map.registers[1].access, Access::Ro);
    assert!(map.registers[1].special);
    assert!(map.registers[3].preserve);
}
