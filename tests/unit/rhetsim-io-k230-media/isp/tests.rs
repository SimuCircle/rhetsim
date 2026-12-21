use rhetsim_io_k230_media::frame::pattern;
use rhetsim_io_k230_media::isp::*;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::MemTarget;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::security::SecurityWorld;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::RwLock;

struct Sink {
    level: AtomicBool,
}

struct Ram {
    data: RwLock<Vec<u8>>,
}

impl MemTarget for Ram {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.data.read().expect("ram").len() as u64
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().expect("ram");
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[offset as usize + i]) << (i * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        for i in 0..size as usize {
            data[offset as usize + i] = (value >> (i * 8)) as u8;
        }
        Ok(())
    }
}

impl IrqSink for Sink {
    fn raise(&self, _irq_num: u32) -> RhetResult<()> {
        self.level.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        self.level.store(false, Ordering::Relaxed);
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        1
    }
}

#[test]
fn configuration_registers_read_back_last_write() {
    let isp = K230Isp::new("isp0", 0x9000_0000);
    isp.write(0x700, MemAccessSize::U32, 1).unwrap();
    assert_eq!(isp.read(0x700, MemAccessSize::U32).unwrap(), 1);
    isp.write(0x700, MemAccessSize::U16, 0x1234).unwrap();
    assert_eq!(isp.read(0x700, MemAccessSize::U32).unwrap(), 0x1234);
}

#[test]
fn media_classes_reject_unknown_config_fields() {
    for class in [
        rhetsim_io_k230_media::csi_class().unwrap(),
        rhetsim_io_k230_media::isp_class().unwrap(),
        rhetsim_io_k230_media::vse_class().unwrap(),
        rhetsim_io_k230_media::dsi_class().unwrap(),
    ] {
        assert!(class
            .validate_config_value(&serde_json::json!({"base": 0x1000}))
            .is_ok());
        assert!(class
            .validate_config_value(&serde_json::json!({"bass": 0x1000}))
            .is_err());
    }
}

#[test]
fn status_clear_pair_starts_idle() {
    let isp = K230Isp::new("isp0", 0x9000_0000);
    assert_eq!(isp.read(STATUS, MemAccessSize::U32).unwrap(), 0);
    assert_eq!(isp.read(MI_STATUS, MemAccessSize::U32).unwrap(), 0);
    isp.write(STATUS_CLEAR, MemAccessSize::U32, 0xFFFF).unwrap();
    assert_eq!(isp.read(STATUS, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn sensor_stream_raises_mi_until_the_driver_clears_it() {
    let isp = K230Isp::new("isp0", 0x9000_0000);
    let sink = Arc::new(Sink {
        level: AtomicBool::new(false),
    });
    isp.attach_irq_port("mi", IrqLine::new(sink.clone(), 127));
    isp.sensor_stream(true);
    assert_ne!(
        isp.read(STATUS, MemAccessSize::U32).unwrap() & u64::from(SYNTHETIC_FRAME_STATUS),
        0
    );
    assert!(sink.level.load(Ordering::Relaxed));
    assert_eq!(
        isp.read(PATH_STATUS, MemAccessSize::U32).unwrap(),
        u64::from(SYNTHETIC_FRAME_PATHS)
    );
    isp.write(
        STATUS_CLEAR,
        MemAccessSize::U32,
        u64::from(SYNTHETIC_FRAME_STATUS),
    )
    .unwrap();
    isp.write(
        PATH_CLEAR,
        MemAccessSize::U32,
        u64::from(SYNTHETIC_FRAME_PATHS),
    )
    .unwrap();
    assert_eq!(isp.read(PATH_STATUS, MemAccessSize::U32).unwrap(), 0);
    isp.write(CONTROL, MemAccessSize::U32, 2).unwrap();
    assert!(!sink.level.load(Ordering::Relaxed));
    assert_eq!(isp.read(STATUS, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn sensor_stream_off_does_not_raise() {
    let isp = K230Isp::new("isp0", 0x9000_0000);
    let sink = Arc::new(Sink {
        level: AtomicBool::new(false),
    });
    isp.attach_irq_port("mi", IrqLine::new(sink.clone(), 127));
    isp.sensor_stream(false);
    assert!(!sink.level.load(Ordering::Relaxed));
}

#[test]
fn enabled_chn1_buffers_receive_a_frame() {
    use rhetsim_kit::mem::MemAttrs;

    let isp = K230Isp::new("isp0", 0x9000_0000);
    let ram = Arc::new(Ram {
        data: RwLock::new(vec![0u8; 0x1_0000]),
    });
    let mut bus = MemBus::new("isp-test");
    bus.map(ram, 0, MemAttrs::rw(), None).expect("map");
    let bus = Arc::new(bus);
    isp.set_bus(bus.clone());
    let sink = Arc::new(Sink {
        level: AtomicBool::new(false),
    });
    isp.attach_irq_port("mi", IrqLine::new(sink.clone(), 127));
    for (plane, (address_register, size_register)) in CHN1_PLANES.iter().enumerate() {
        isp.write(
            *address_register,
            MemAccessSize::U32,
            0x1000 + plane as u64 * 0x100,
        )
        .unwrap();
        isp.write(*size_register, MemAccessSize::U32, 0x20).unwrap();
    }
    assert_eq!(isp.frames(), 0);
    isp.write(CHN1_ENABLE, MemAccessSize::U32, 1).unwrap();
    assert_eq!(isp.frames(), 0);
    isp.sensor_stream(true);
    assert_eq!(isp.frames(), 1);
    assert!(sink.level.load(Ordering::Relaxed));
    assert_ne!(isp.first_checksum(), 0);
    let expected = pattern(FRAME_CHANNEL, 0, 1, 0x20);
    for (i, byte) in expected.iter().enumerate() {
        assert_eq!(
            bus.read_bytes(0x1100 + i as u64, 1, 0, SecurityWorld::Normal)
                .unwrap()[0],
            *byte
        );
    }
    isp.write(PATH_CLEAR, MemAccessSize::U32, 0x3F).unwrap();
    isp.write(CONTROL, MemAccessSize::U32, 0).unwrap();
    assert!(!sink.level.load(Ordering::Relaxed));
}
