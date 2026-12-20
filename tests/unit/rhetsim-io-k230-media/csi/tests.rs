use rhetsim_core::mem::MemTarget;
use rhetsim_io_k230_media::csi::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn registers_read_back_last_write() {
    let csi = K230Csi::new("csi0", 0x9000_9000);
    csi.write(0xB0, MemAccessSize::U32, 7).unwrap();
    assert_eq!(csi.read(0xB0, MemAccessSize::U32).unwrap(), 7);
    csi.write(0x800 | 0x60, MemAccessSize::U32, 0x2A).unwrap();
    assert_eq!(csi.read(0x860, MemAccessSize::U32).unwrap(), 0x2A);
}
