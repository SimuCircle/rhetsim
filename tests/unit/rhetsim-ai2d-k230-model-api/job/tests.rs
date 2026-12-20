#[test]
fn negative_strides_are_rejected_not_panics() {
    let bus = bus();
    // src[1] < src[0] underflows the old plain subtraction.
    let mut w = config();
    w[1] = w[0].saturating_sub(0x80); // src[1] below src[0]
    assert!(matches!(
        execute(&w, &bus, 2, SecurityWorld::Normal),
        Err("channel stride")
    ));
    // Same for the destination stride.
    let mut w = config();
    w[5] = w[4].saturating_sub(0x100);
    assert!(matches!(
        execute(&w, &bus, 2, SecurityWorld::Normal),
        Err("channel stride")
    ));
}

#[test]
fn clamp_index_survives_zero_limit() {
    assert_eq!(clamp_index(5, 0), 0);
    assert_eq!(clamp_index(-5, 0), 0);
    assert_eq!(clamp_index(2, 3), 2);
    assert_eq!(clamp_index(9, 3), 2);
}

use rhetsim_ai2d_k230_model_api::job::*;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_kit::security::SecurityWorld;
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

fn bus() -> Arc<MemBus> {
    let mut bus = MemBus::new("ai2d-test");
    bus.map(Arc::new(Ram::new(0x1_0000)), 0, MemAttrs::rw(), None)
        .expect("map ddr");
    Arc::new(bus)
}

/// 4x4 two-channel source, scale 2, one 2x2 tile at the origin.
fn config() -> [u32; 36] {
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1010; // plane stride 16 = 4x4
    w[2] = 0x1020;
    w[3] = 0x1030;
    w[4] = 0x2000;
    w[5] = 0x2004; // 2x2 planes
    w[6] = 0x2008;
    w[7] = 0x200c;
    w[8] = 4 | (4 << 16);
    w[10] = 2 | (2 << 16);
    w[12] = 2048.0f32.to_bits(); // scale_x = 2
    w[15] = 2048.0f32.to_bits(); // scale_y = 2
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[31] = 2 | (2 << 16);
    w[34] = 0; // src_x
    w[35] = 0x8000_0000; // enable, dst_x/dst_y = 0
    w
}

#[test]
fn bilinear_tile_matches_float_reference() {
    let bus = bus();
    let data: Vec<u8> = (0..32).map(|i| (i * 11 + 3) as u8).collect();
    bus.write_bytes(0x1000, &data, 2, SecurityWorld::Normal)
        .expect("source");
    let w = config();
    let outcome = execute(&w, &bus, 2, SecurityWorld::Normal).expect("job");
    assert!(!outcome.cmd_id);
    assert_eq!(outcome.work.jobs, 1);
    assert_eq!(outcome.work.output_pixels, 8);
    assert_eq!(outcome.work.taps, 32);
    assert_eq!(outcome.work.src_bytes, 32);
    assert_eq!(outcome.work.dst_bytes, 8);
    assert_eq!(outcome.work.dma_reads, 8);
    assert_eq!(outcome.work.dma_writes, 4);
    let out = bus
        .read_bytes(0x2000, 8, 2, SecurityWorld::Normal)
        .expect("dest");
    // Content pixel (0,0): src (0.5, 0.5) -> average of the 2x2
    // neighbourhood (3, 14, 47, 58) = 30.5, rounded up.
    assert_eq!(out[0], 31);
    // Pixel (1,1): src (2.5, 2.5) -> rows 2/3, cols 2/3 = 140.5.
    let p = |y: usize, x: usize| data[y * 4 + x] as f64;
    let expect = (p(2, 2) + p(2, 3) + p(3, 2) + p(3, 3)) / 4.0;
    assert_eq!(out[3], expect.round() as u8);
    assert_eq!(out[3], 141);
}

#[test]
fn unsupported_mode_reports_error() {
    let bus = bus();
    let mut w = config();
    w[18] = (w[18] & !(3 << 8)) | (3 << 8); // cv2_bilinear
    assert!(execute(&w, &bus, 2, SecurityWorld::Normal).is_err());
}

#[test]
fn measure_matches_execute_on_a_plain_tile() {
    let bus = bus();
    let data: Vec<u8> = (0..32).map(|i| (i * 7 + 1) as u8).collect();
    bus.write_bytes(0x1000, &data, 2, SecurityWorld::Normal)
        .expect("source");
    let w = config();
    let cfg = decode(&w).expect("config");
    let expected = rhetsim_ai2d_k230_model_api::work_counters::measure(&cfg);
    let outcome = execute(&w, &bus, 2, SecurityWorld::Normal).expect("job");
    assert_eq!(outcome.work, expected);
}

#[test]
fn measure_matches_execute_with_padding() {
    let bus = bus();
    let data: Vec<u8> = (0..64).map(|i| (i * 5 + 9) as u8).collect();
    bus.write_bytes(0x1000, &data, 2, SecurityWorld::Normal)
        .expect("source");
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1020;
    w[2] = 0x1040;
    w[3] = 0x1060;
    w[4] = 0x2000;
    w[5] = 0x2010;
    w[6] = 0x2020;
    w[7] = 0x2030;
    w[8] = 8 | (8 << 16);
    w[10] = 4 | (4 << 16);
    w[12] = 2048.0f32.to_bits();
    w[15] = 2048.0f32.to_bits();
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[28] = 1 | (1 << 16);
    w[31] = 2 | (2 << 16);
    w[34] = 0;
    w[35] = 0x8000_0000 | (1 << 16);
    let cfg = decode(&w).expect("config");
    let expected = rhetsim_ai2d_k230_model_api::work_counters::measure(&cfg);
    let outcome = execute(&w, &bus, 2, SecurityWorld::Normal).expect("job");
    assert_eq!(outcome.work, expected);
    assert_eq!(outcome.work.pad_pixels, 8);
}
