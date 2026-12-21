use rhetsim_core::mem::MemTarget;
use rhetsim_io_mailbox::*;
use rhetsim_kit::mem::MemAccessSize;

fn device() -> Mailbox {
    Mailbox::new("mb0", 0x9110_4000u64)
}

fn write(dev: &Mailbox, offset: u64, value: u32) {
    dev.write(offset, MemAccessSize::U32, value as u64).unwrap();
}

fn read(dev: &Mailbox, offset: u64) -> u32 {
    dev.read(offset, MemAccessSize::U32).unwrap() as u32
}

#[test]
fn hardlock_is_read_to_acquire() {
    let dev = device();
    // A read of a free semaphore acquires it and returns 0; the next read
    // sees it held.  Unlock writes 0 after reading the nonzero value.
    assert_eq!(read(&dev, HARDLOCK_OFFSET + 3 * 4), 0);
    assert_eq!(read(&dev, HARDLOCK_OFFSET + 3 * 4), 1);
    write(&dev, HARDLOCK_OFFSET + 3 * 4, 0);
    assert_eq!(read(&dev, HARDLOCK_OFFSET + 3 * 4), 0);
}

#[test]
fn hardlock_does_not_disturb_mailbox_status() {
    let dev = device();
    write(&dev, REG_EN, EN_INTR);
    write(&dev, REG_SET, 0);
    assert_eq!(read(&dev, REG_STATUS) & 0x3, 1);
    // The Linux hardlock driver's missing +0xA0 base reads REG_STATUS;
    // that must stay the mailbox status, not become a semaphore.
    assert_eq!(read(&dev, REG_STATUS) & 0x3, 1);
}

#[test]
fn set_and_clear_track_counters() {
    let dev = device();
    write(&dev, REG_EN, EN_INTR);
    write(&dev, REG_SET, 0);
    assert_eq!(read(&dev, REG_STATUS) & 0x3, 1);
    write(&dev, REG_SET, 0);
    assert_eq!(read(&dev, REG_STATUS) & 0x3, 2);
    write(&dev, REG_CLEAR, 0);
    assert_eq!(read(&dev, REG_STATUS) & 0x3, 1);
    write(&dev, REG_CLEAR, 0);
    assert_eq!(read(&dev, REG_STATUS) & 0x3, 0);
}

#[test]
fn enable_gates_the_interrupt() {
    let dev = device();
    write(&dev, REG_SET, 0);
    assert!(!dev.state.lock().unwrap()[0].asserted());
    write(&dev, REG_EN, EN_INTR);
    assert!(dev.state.lock().unwrap()[0].asserted());
    write(&dev, REG_EN, 0);
    assert!(!dev.state.lock().unwrap()[0].asserted());
}

#[test]
fn opposite_direction_uses_the_same_line() {
    let dev = device();
    write(&dev, REG_EN_OTHER, EN_INTR);
    write(&dev, REG_SET_OTHER, 0);
    assert!(dev.state.lock().unwrap()[0].asserted());
    write(&dev, REG_CLEAR_OTHER, 0);
    assert!(!dev.state.lock().unwrap()[0].asserted());
}

#[test]
fn soft_reset_clears_counts() {
    let dev = device();
    write(&dev, REG_EN, EN_INTR);
    write(&dev, REG_SET, 3);
    write(&dev, REG_EN, EN_INTR | EN_SOFT_RST);
    assert_eq!(read(&dev, REG_STATUS), 0);
}

#[test]
fn soft_reset_keeps_the_enable_written_in_the_same_store() {
    let dev = device();
    write(&dev, REG_EN, (1 << 16) | EN_SOFT_RST | EN_INTR);
    assert_eq!(read(&dev, REG_EN), (1 << 16) | EN_SOFT_RST | EN_INTR);
    write(&dev, REG_SET, 0);
    assert!(dev.state.lock().unwrap()[0].asserted());
}

#[test]
fn class_typed_config_rejects_unknown_fields() {
    let class = mailbox_class().unwrap();
    assert!(class
        .validate_config_value(&serde_json::json!({"base": 0x9110_4000u64}))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"bass": 0x9110_4000u64}))
        .is_err());
}
