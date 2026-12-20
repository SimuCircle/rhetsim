use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::MemTarget;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::mem::{MemAccessSize, MemAttrs};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kpu_k230::isa;
use rhetsim_kpu_k230::*;
use std::sync::{Arc, RwLock};

struct Ram {
    data: RwLock<Vec<u8>>,
}

impl Ram {
    fn new(size: usize) -> Self {
        Self {
            data: RwLock::new(vec![0u8; size]),
        }
    }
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
        let start = offset as usize;
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[start + i]) << (i * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        for i in 0..size as usize {
            data[start + i] = (value >> (i * 8)) as u8;
        }
        Ok(())
    }
}

fn kpu_with_end_program() -> Kpu {
    let mut bus = MemBus::new("kpu-unit");
    bus.map(Arc::new(Ram::new(0x1_0000)), 0, MemAttrs::rw(), None)
        .expect("map ddr");
    bus.map(
        Arc::new(Ram::new(0x1000)),
        0x8000_0000,
        MemAttrs::rw(),
        None,
    )
    .expect("map l2 window");
    let program = isa::encode("END", &[("rs", 0)]).expect("encode END");
    bus.write_bytes(0x1000, &program, 2, SecurityWorld::Root)
        .expect("program");
    Kpu::with_bus("kpu0", 0x8040_0000, Arc::new(bus))
}

#[test]
fn reset_is_idle() {
    let kpu = Kpu::new("kpu0", 0x8040_0000);
    let status = kpu.read(REG_STATUS, MemAccessSize::U64).expect("status");
    assert_eq!((status >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_eq!(status & STATUS_INTR, 0);
}

#[test]
fn ctrl_write_mask_and_status_image() {
    let kpu = kpu_with_end_program();
    kpu.write(REG_START_PC, MemAccessSize::U32, 0x1000)
        .expect("start pc");
    kpu.write(REG_END_PC, MemAccessSize::U32, 0x1000)
        .expect("end pc");
    // Enable with a 64-bit value+mask write, as the runtime does.
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0009_0000_0009)
        .expect("ctrl");
    let status = kpu.read(REG_STATUS, MemAccessSize::U64).expect("status");
    assert_eq!((status >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_ne!(status & STATUS_INTR, 0, "completion interrupt pending");
    assert_eq!(kpu.last_pc_range(), (0x1000, 0x1000));
    assert_eq!(kpu.jobs(), 1);
    // Driver ack clears the interrupt.
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0004_0000_0004)
        .expect("ack");
    let status = kpu.read(REG_STATUS, MemAccessSize::U64).expect("status");
    assert_eq!(status & STATUS_INTR, 0);
}
