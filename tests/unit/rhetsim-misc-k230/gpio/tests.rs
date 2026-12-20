use rhetsim_core::mem::MemTarget;
use rhetsim_core::unit::Unit;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_misc_k230::gpio::*;

fn write(gpio: &K230Gpio, offset: u64, value: u32) {
    gpio.write(offset, MemAccessSize::U32, u64::from(value))
        .unwrap();
}

fn read(gpio: &K230Gpio, offset: u64) -> u32 {
    gpio.read(offset, MemAccessSize::U32).unwrap() as u32
}

#[test]
fn output_pins_read_back() {
    let gpio = K230Gpio::new("gpio0", 0x9140_B000);
    write(&gpio, DIRECTION, 1);
    write(&gpio, DATA_OUTPUT, 1);
    assert_eq!(read(&gpio, DATA_INPUT), 1);
    assert_eq!(read(&gpio, VER_ID), VERSION);
}

#[test]
fn input_pins_read_zero() {
    let gpio = K230Gpio::new("gpio0", 0x9140_B000);
    write(&gpio, DATA_OUTPUT, 0xFFFF_FFFF);
    assert_eq!(read(&gpio, DATA_INPUT), 0);
}

#[test]
fn reset_clears_bank() {
    let mut gpio = K230Gpio::new("gpio0", 0x9140_B000);
    write(&gpio, DIRECTION, 0xFF);
    gpio.reset().unwrap();
    assert_eq!(read(&gpio, DIRECTION), 0);
}
