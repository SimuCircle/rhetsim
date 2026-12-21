use rhetsim_core::mem::MemTarget;
use rhetsim_io_i2c_dw::*;
use rhetsim_kit::mem::MemAccessSize;

fn controller(address: u8) -> DwI2c {
    let mut i2c = DwI2c::new("i2c3", 0x9140_8000);
    i2c.attach_device(address, Box::new(ov5647(address)));
    i2c
}

fn write(i2c: &DwI2c, offset: u64, value: u32) {
    i2c.write(offset, MemAccessSize::U32, u64::from(value))
        .unwrap();
}

fn read(i2c: &DwI2c, offset: u64) -> u32 {
    i2c.read(offset, MemAccessSize::U32).unwrap() as u32
}

#[test]
fn enable_status_mirrors_enable() {
    let i2c = controller(0x36);
    write(&i2c, IC_ENABLE, 1);
    assert_eq!(read(&i2c, IC_ENABLE_STATUS) & 1, 1);
    assert_eq!(
        read(&i2c, IC_STATUS) & (STATUS_TFNF | STATUS_TFE),
        STATUS_TFNF | STATUS_TFE
    );
    write(&i2c, IC_ENABLE, 0);
    assert_eq!(read(&i2c, IC_ENABLE_STATUS) & 1, 0);
}

#[test]
fn sensor_probe_transfer_returns_chip_id() {
    let i2c = controller(0x36);
    write(&i2c, IC_ENABLE, 1);
    write(&i2c, IC_TAR, 0x36);
    // Register pointer 0x300A, written as two plain data bytes.
    write(&i2c, IC_DATA_CMD, 0x30);
    write(&i2c, IC_DATA_CMD, 0x0A);
    // One read command with STOP.
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP);
    assert_ne!(read(&i2c, IC_STATUS) & STATUS_RFNE, 0);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0x56);
    assert_ne!(read(&i2c, IC_RAW_INTR_STAT) & RAW_STOP_DET, 0);
    read(&i2c, IC_CLR_STOP_DET);
    assert_eq!(read(&i2c, IC_RAW_INTR_STAT) & RAW_STOP_DET, 0);

    // Second read continues at 0x300B (auto-increment).
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0x47);
}

#[test]
fn exposure_registers_return_data() {
    let i2c = controller(0x36);
    write(&i2c, IC_ENABLE, 1);
    write(&i2c, IC_TAR, 0x36);
    write(&i2c, IC_DATA_CMD, 0x35);
    write(&i2c, IC_DATA_CMD, 0x02);
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0xA0);
}

#[test]
fn unknown_slave_sets_tx_abort() {
    let i2c = DwI2c::new("i2c4", 0x9140_9000);
    write(&i2c, IC_ENABLE, 1);
    write(&i2c, IC_TAR, 0x3B);
    write(&i2c, IC_DATA_CMD, 0x00);
    assert_ne!(read(&i2c, IC_RAW_INTR_STAT) & RAW_TX_ABRT, 0);
    read(&i2c, IC_CLR_TX_ABRT);
    assert_eq!(read(&i2c, IC_RAW_INTR_STAT) & RAW_TX_ABRT, 0);
}

#[test]
fn plain_registers_read_back_last_write() {
    let i2c = controller(0x36);
    write(&i2c, 0x00, 0x0064);
    assert_eq!(read(&i2c, 0x00), 0x0064);
    write(&i2c, 0x1C, 0x1234);
    assert_eq!(read(&i2c, 0x1C), 0x1234);
}

#[test]
fn data_cmd_write_does_not_drain_the_rx_fifo() {
    let i2c = controller(0x36);
    write(&i2c, IC_ENABLE, 1);
    write(&i2c, IC_TAR, 0x36);
    write(&i2c, IC_DATA_CMD, 0x30);
    write(&i2c, IC_DATA_CMD, 0x0A);
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ);
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ);
    // Issuing a TX write while RX data is queued must not read-merge-write
    // through read_register(IC_DATA_CMD), which pops the RX FIFO.
    write(&i2c, IC_DATA_CMD, 0x00);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0x56);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0x47);
}

#[test]
fn disabled_controller_ignores_data_commands() {
    let i2c = controller(0x36);
    write(&i2c, IC_TAR, 0x36);
    write(&i2c, IC_DATA_CMD, 0x30);
    write(&i2c, IC_DATA_CMD, 0x0A);
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP);
    assert_eq!(read(&i2c, IC_STATUS) & STATUS_RFNE, 0);
    assert_eq!(read(&i2c, IC_RAW_INTR_STAT) & RAW_STOP_DET, 0);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0);
    // Enabling afterwards executes transfers normally.
    write(&i2c, IC_ENABLE, 1);
    write(&i2c, IC_TAR, 0x36);
    write(&i2c, IC_DATA_CMD, 0x30);
    write(&i2c, IC_DATA_CMD, 0x0A);
    write(&i2c, IC_DATA_CMD, DATA_CMD_READ | DATA_CMD_STOP);
    assert_eq!(read(&i2c, IC_DATA_CMD), 0x56);
}

#[test]
fn class_typed_config_rejects_unknown_keys_and_devices() {
    let class = i2c_class().unwrap();
    assert!(class
        .validate_config_value(&serde_json::json!({
            "base": 0x9140_5000u64,
            "devices": [{"address": 0x36, "model": "ov5647", "stream_unit": "isp0"}]
        }))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"bass": 0x9140_5000u64}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({
            "devices": [{"address": 0x80, "model": "ov5647"}]
        }))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({
            "devices": [{"address": 0x36, "model": "unknown"}]
        }))
        .is_err());
}
