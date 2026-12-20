use rhetsim_io_i2c_dw::device::*;

#[test]
fn sensor_reads_chip_id_after_pointer_write() {
    let mut sensor = ov5647(0x36);
    assert!(sensor.start(0x36));
    sensor.write_byte(0x30);
    sensor.write_byte(0x0A);
    assert_eq!(sensor.read_byte(), 0x56);
    assert_eq!(sensor.read_byte(), 0x47);
}

#[test]
fn repeated_start_keeps_the_pointer() {
    let mut sensor = ov5647(0x36);
    assert!(sensor.start(0x36));
    sensor.write_byte(0x35);
    sensor.write_byte(0x02);
    sensor.restart();
    assert_eq!(sensor.read_byte(), 0xA0);
}

#[test]
fn writes_land_in_the_register_file() {
    let mut sensor = ov5647(0x36);
    assert!(sensor.start(0x36));
    sensor.write_byte(0x30);
    sensor.write_byte(0x00);
    sensor.write_byte(0x11);
    sensor.stop();
    assert!(sensor.start(0x36));
    sensor.write_byte(0x30);
    sensor.write_byte(0x00);
    assert_eq!(sensor.read_byte(), 0x11);
}

#[test]
fn wrong_address_nacks() {
    let mut sensor = ov5647(0x36);
    assert!(!sensor.start(0x3B));
}
