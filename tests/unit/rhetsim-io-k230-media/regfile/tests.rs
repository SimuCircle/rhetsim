use rhetsim_io_k230_media::regfile::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn word_access_round_trips() {
    let mut registers = RegFile::new();
    registers.write(0x20, MemAccessSize::U32, 0x1234_5678);
    assert_eq!(registers.read(0x20, MemAccessSize::U32), 0x1234_5678);
}

#[test]
fn byte_lanes_share_a_word() {
    let mut registers = RegFile::new();
    registers.write(0x21, MemAccessSize::U8, 0xAB);
    assert_eq!(registers.read(0x20, MemAccessSize::U32), 0x0000_AB00);
    assert_eq!(registers.read(0x21, MemAccessSize::U8), 0xAB);
}
