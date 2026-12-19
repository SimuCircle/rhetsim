use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_mem_sram::*;

#[test]
fn test_sram_read_write() {
    let sram = Sram::new("test-sram", 1024);
    sram.write(0, MemAccessSize::U32, 0xCAFEBABE).unwrap();
    assert_eq!(sram.read(0, MemAccessSize::U32).unwrap(), 0xCAFEBABE);
}

#[test]
fn test_sram_bulk() {
    let sram = Sram::new("test-sram", 1024);
    let src = b"SRAM test";
    sram.write_bulk(0, src).unwrap();
    let mut dst = vec![0u8; src.len()];
    sram.read_bulk(0, &mut dst).unwrap();
    assert_eq!(&dst, src);
}
