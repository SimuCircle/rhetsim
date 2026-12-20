use rhetsim_io_k230_media::frame::pattern;
use rhetsim_io_k230_media::vse::*;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::MemAttrs;
use rhetsim_kit::mem::MemTarget;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::security::SecurityWorld;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::RwLock;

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
    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let data = self.data.read().expect("ram");
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[offset as usize + i]) << (i * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        let mut data = self.data.write().expect("ram");
        for i in 0..size as usize {
            data[offset as usize + i] = (value >> (i * 8)) as u8;
        }
        Ok(())
    }
}

struct Sink {
    level: AtomicBool,
}

impl IrqSink for Sink {
    fn raise(&self, _irq_num: u32) -> OmniResult<()> {
        self.level.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> OmniResult<()> {
        self.level.store(false, Ordering::Relaxed);
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        1
    }
}

fn vse_with_bus() -> (K230Vse, Arc<MemBus>, Arc<Sink>) {
    let vse = K230Vse::new("vse0", 0x9000_8000);
    let ram = Arc::new(Ram {
        data: RwLock::new(vec![0u8; 0x1_0000]),
    });
    let mut bus = MemBus::new("vse-test");
    bus.map(ram, 0, MemAttrs::rw(), None).expect("map");
    let bus = Arc::new(bus);
    vse.set_bus(bus.clone());
    let sink = Arc::new(Sink {
        level: AtomicBool::new(false),
    });
    vse.attach_irq(IrqLine::new(sink.clone(), 204));
    (vse, bus, sink)
}

fn program(vse: &K230Vse, channel: usize, address: u32, size: u32) {
    let base = MI_BLOCKS[channel];
    vse.write(base + 0x14, MemAccessSize::U32, u64::from(address))
        .unwrap();
    vse.write(base + 0x18, MemAccessSize::U32, u64::from(size))
        .unwrap();
}

#[test]
fn enable_after_programming_injects_a_frame() {
    let (vse, bus, sink) = vse_with_bus();
    program(&vse, 1, 0x1000, 32);
    vse.write(MI_MASK, MemAccessSize::U32, 0x7).unwrap();
    vse.write(MI_CONTROL, MemAccessSize::U32, 1 << 1).unwrap();
    assert_eq!(vse.frames(), 1);
    assert_ne!(vse.read(MI_STATUS, MemAccessSize::U32).unwrap() & 2, 0);
    assert!(sink.level.load(Ordering::Relaxed));
    let expected = pattern(1, 0, 0, 32);
    for (i, byte) in expected.iter().enumerate() {
        assert_eq!(
            bus.read_bytes(0x1000 + i as u64, 1, 0, SecurityWorld::Normal)
                .unwrap()[0],
            *byte
        );
    }
    vse.write(MI_CLEAR, MemAccessSize::U32, 2).unwrap();
    assert_eq!(vse.read(MI_STATUS, MemAccessSize::U32).unwrap() & 2, 0);
    assert!(!sink.level.load(Ordering::Relaxed));
}

#[test]
fn pending_frame_blocks_reinjection() {
    let (vse, _, _) = vse_with_bus();
    program(&vse, 1, 0x1000, 32);
    vse.write(MI_CONTROL, MemAccessSize::U32, 1 << 1).unwrap();
    assert_eq!(vse.frames(), 1);
    // Reprogramming the buffer while the frame is pending must not inject.
    program(&vse, 1, 0x2000, 32);
    assert_eq!(vse.frames(), 1);
}

#[test]
fn mask_suppresses_the_interrupt() {
    let (vse, _, sink) = vse_with_bus();
    program(&vse, 1, 0x1000, 32);
    vse.write(MI_MASK, MemAccessSize::U32, 0).unwrap();
    vse.write(MI_CONTROL, MemAccessSize::U32, 1 << 1).unwrap();
    assert_eq!(vse.frames(), 1);
    assert!(!sink.level.load(Ordering::Relaxed));
}

#[test]
fn frame_limit_stops_injection() {
    let (vse, _, _) = vse_with_bus();
    vse.set_frame_limit(1);
    program(&vse, 1, 0x1000, 32);
    vse.write(MI_CONTROL, MemAccessSize::U32, 1 << 1).unwrap();
    assert_eq!(vse.frames(), 1);
    vse.write(MI_CLEAR, MemAccessSize::U32, 2).unwrap();
    program(&vse, 1, 0x2000, 32);
    assert_eq!(vse.frames(), 1);
}

#[test]
fn out_of_dram_buffers_are_rejected() {
    let (vse, _, _) = vse_with_bus();
    program(&vse, 1, 0xFFFF_F000, 0x1000);
    vse.write(MI_CONTROL, MemAccessSize::U32, 1 << 1).unwrap();
    assert_eq!(vse.frames(), 0);
}
