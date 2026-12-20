use rhetsim_core::mem::MemTarget;
use rhetsim_io_k230_media::dsi::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn phy_status_reports_lock() {
    let dsi = K230Dsi::new("dsi0", 0x9085_0000);
    assert_eq!(dsi.read(PHY_STATUS, MemAccessSize::U32).unwrap(), PHY_LOCK);
    assert_eq!(
        dsi.read(PHY_LANES, MemAccessSize::U32).unwrap(),
        PHY_LANES_READY
    );
    dsi.write(PHY_STATUS, MemAccessSize::U32, 0x10003).unwrap();
    assert_eq!(dsi.read(PHY_STATUS, MemAccessSize::U32).unwrap(), PHY_LOCK);
}

#[test]
fn other_registers_read_back() {
    let dsi = K230Dsi::new("dsi0", 0x9085_0000);
    dsi.write(0xB4, MemAccessSize::U32, 2).unwrap();
    assert_eq!(dsi.read(0xB4, MemAccessSize::U32).unwrap(), 2);
    assert_eq!(dsi.read(0xA0, MemAccessSize::U32).unwrap(), 0);
}
