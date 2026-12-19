use rhetsim_bus_pci::*;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::prelude::MemTarget;
use rhetsim_kit::security::SecurityWorld;
use std::sync::Arc;

fn make_ep(bdf: Bdf, vendor: u16, device: u16, bar_base: u64) -> PcieEndpoint {
    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base("vram", 0x1000, 0));
    let mut ep = PcieEndpoint::new(bdf, vendor, device, 0x030000);
    ep.add_bar(0, bar_base, 0x1000, dram);
    ep
}

#[test]
fn test_bdf_display() {
    let bdf = Bdf::new(0, 1, 0);
    assert_eq!(format!("{bdf}"), "00:01.0");
}

#[test]
fn test_bdf_ecam_offset() {
    let bdf = Bdf::new(0, 2, 1);
    // bus=0, device=2 (<<15 = 0x10000), function=1 (<<12 = 0x1000)
    assert_eq!(bdf.ecam_offset(), 0x0001_1000);
}

#[test]
fn test_config_space_identity() {
    let cfg = PcieConfigSpace::new(0x1234, 0x5678, 0x030000);
    assert_eq!(cfg.read_u16(CFG_VENDOR_ID), 0x1234);
    assert_eq!(cfg.read_u16(CFG_DEVICE_ID), 0x5678);
    assert_eq!(cfg.read_u8(CFG_HEADER_TYPE), 0x00);
    assert_eq!(cfg.read_u8(0x0B), 0x03);
}

#[test]
fn test_config_space_bar_readback() {
    let mut cfg = PcieConfigSpace::new(0xAAAA, 0xBBBB, 0);
    cfg.set_bar(0, 0xF000_0000);
    cfg.set_bar(2, 0xE000_0000);
    assert_eq!(cfg.bar(0), 0xF000_0000);
    assert_eq!(cfg.bar(1), 0);
    assert_eq!(cfg.bar(2), 0xE000_0000);
}

#[test]
fn test_config_space_readonly_fields() {
    let mut cfg = PcieConfigSpace::new(0x1234, 0x5678, 0x030000);
    cfg.write_u16(CFG_VENDOR_ID, 0xFFFF);
    assert_eq!(cfg.read_u16(CFG_VENDOR_ID), 0x1234);
    cfg.write_u16(CFG_COMMAND, 0x0007);
    assert_eq!(cfg.read_u16(CFG_COMMAND), 0x0007);
}

#[test]
fn test_endpoint_bdf() {
    let ep = make_ep(Bdf::new(0, 3, 0), 0x10DE, 0x2204, 0xC000_0000);
    assert_eq!(ep.bdf(), Bdf::new(0, 3, 0));
    assert_eq!(ep.vendor_id(), 0x10DE);
    assert_eq!(ep.device_id(), 0x2204);
    assert_eq!(ep.bars().len(), 1);
    assert_eq!(ep.bars()[0].base, 0xC000_0000);
}

#[test]
fn test_endpoint_multiple_bars() {
    let bdf = Bdf::new(0, 0, 0);
    let mut ep = PcieEndpoint::new(bdf, 0x1234, 0x5678, 0);
    let dram0 = Arc::new(rhetsim_mem_dram::Dram::with_base("bar0", 0x1000, 0));
    let dram1 = Arc::new(rhetsim_mem_dram::Dram::with_base("bar1", 0x4000, 0));
    ep.add_bar(0, 0xA000_0000, 0x1000, dram0);
    ep.add_bar(2, 0xB000_0000, 0x4000, dram1);
    assert_eq!(ep.bars().len(), 2);
    assert_eq!(ep.config_read(CFG_BAR0), 0xA000_0000);
    assert_eq!(ep.config_read(CFG_BAR0 + 8), 0xB000_0000); // BAR2
}

#[test]
fn test_rc_ecam_config_read() {
    let rc = PcieRootComplex::new("pcie0", 0x3000_0000);
    let ep = make_ep(Bdf::new(0, 1, 0), 0xABCD, 0x1234, 0xD000_0000);
    rc.attach(Box::new(ep));

    // ECAM offset for bus=0, device=1, function=0: (1 << 15) = 0x8000
    let vendor = rc.read(0x8000, MemAccessSize::U16).unwrap();
    assert_eq!(vendor, 0xABCD);
    let device = rc.read(0x8002, MemAccessSize::U16).unwrap();
    assert_eq!(device, 0x1234);
    // Full dword at offset 0
    let id = rc.read(0x8000, MemAccessSize::U32).unwrap();
    assert_eq!(id & 0xFFFF, 0xABCD);
    assert_eq!(id >> 16, 0x1234);
}

#[test]
fn test_rc_ecam_config_write() {
    let rc = PcieRootComplex::new("pcie0", 0x3000_0000);
    let ep = make_ep(Bdf::new(0, 0, 0), 0xBEEF, 0xCAFE, 0xD000_0000);
    rc.attach(Box::new(ep));

    // Write command register via ECAM MMIO
    rc.write(CFG_COMMAND as u64, MemAccessSize::U16, 0x0006)
        .unwrap();
    let cmd = rc.read(CFG_COMMAND as u64, MemAccessSize::U16).unwrap();
    assert_eq!(cmd, 0x0006);

    // Verify vendor_id is still read-only
    rc.write(CFG_VENDOR_ID as u64, MemAccessSize::U16, 0xFFFF)
        .unwrap();
    let vendor = rc.read(CFG_VENDOR_ID as u64, MemAccessSize::U16).unwrap();
    assert_eq!(vendor, 0xBEEF);
}

#[test]
fn test_rc_nonexistent_device() {
    let rc = PcieRootComplex::new("pcie0", 0x3000_0000);
    // No devices attached — should return 0xFFFF_FFFF
    let val = rc.read(0x0000, MemAccessSize::U32).unwrap();
    assert_eq!(val, 0xFFFF_FFFF);
    let val16 = rc.read(0x0000, MemAccessSize::U16).unwrap();
    assert_eq!(val16, 0xFFFF);
}

#[test]
fn test_rc_bar_mapping_to_membus() {
    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base("vram", 0x1000, 0));
    let mut ep = PcieEndpoint::new(Bdf::new(0, 0, 0), 0x10DE, 0x2204, 0x030200);
    ep.add_bar(0, 0xC000_0000, 0x1000, dram.clone() as Arc<dyn MemTarget>);

    let rc = PcieRootComplex::new("pcie0", 0xFE00_0000);
    rc.attach(Box::new(ep));

    let mut bus = MemBus::new("sys-bus");
    rc.map_bars(&mut bus).unwrap();
    let bus = Arc::new(bus);

    bus.write(
        0xC000_0000,
        MemAccessSize::U32,
        0xDEAD_BEEF,
        0,
        SecurityWorld::Root,
    )
    .unwrap();
    let val = bus
        .read(0xC000_0000, MemAccessSize::U32, 0, SecurityWorld::Root)
        .unwrap();
    assert_eq!(val, 0xDEAD_BEEF);
    assert_eq!(dram.read(0, MemAccessSize::U32).unwrap(), 0xDEAD_BEEF);
}

#[test]
fn test_multiple_devices_bdf() {
    let rc = PcieRootComplex::new("pcie0", 0x3000_0000);

    let ep1 = make_ep(Bdf::new(0, 0, 0), 0x1111, 0x2222, 0xA000_0000);
    let ep2 = make_ep(Bdf::new(0, 1, 0), 0x3333, 0x4444, 0xB000_0000);
    rc.attach(Box::new(ep1));
    rc.attach(Box::new(ep2));

    // Device 0 at ECAM offset 0
    let id0 = rc.read(0x0000, MemAccessSize::U32).unwrap();
    assert_eq!(id0 & 0xFFFF, 0x1111);

    // Device 1 at ECAM offset 0x8000 (device=1 << 15)
    let id1 = rc.read(0x8000, MemAccessSize::U32).unwrap();
    assert_eq!(id1 & 0xFFFF, 0x3333);

    // BDF-based API
    assert_eq!(rc.config_read_bdf(Bdf::new(0, 0, 0), 0) & 0xFFFF, 0x1111);
    assert_eq!(rc.config_read_bdf(Bdf::new(0, 1, 0), 0) & 0xFFFF, 0x3333);
}

#[test]
fn test_ecam_u8_read() {
    let rc = PcieRootComplex::new("pcie0", 0x3000_0000);
    let ep = make_ep(Bdf::new(0, 0, 0), 0xAB_CD, 0x12_34, 0xD000_0000);
    rc.attach(Box::new(ep));

    // Byte 0 of vendor_id (little-endian)
    let b0 = rc.read(0x00, MemAccessSize::U8).unwrap();
    assert_eq!(b0, 0xCD);
    let b1 = rc.read(0x01, MemAccessSize::U8).unwrap();
    assert_eq!(b1, 0xAB);
    // Byte 2 = device_id low
    let b2 = rc.read(0x02, MemAccessSize::U8).unwrap();
    assert_eq!(b2, 0x34);
    let b3 = rc.read(0x03, MemAccessSize::U8).unwrap();
    assert_eq!(b3, 0x12);
}

#[test]
fn test_config_write_bdf() {
    let rc = PcieRootComplex::new("pcie0", 0x3000_0000);
    let ep = make_ep(Bdf::new(0, 2, 0), 0x1234, 0x5678, 0xC000_0000);
    rc.attach(Box::new(ep));

    rc.config_write_bdf(Bdf::new(0, 2, 0), CFG_COMMAND, 0x0007);
    let cmd = rc.config_read_bdf(Bdf::new(0, 2, 0), CFG_COMMAND);
    assert_eq!(cmd & 0xFFFF, 0x0007);
}
