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

#[test]
fn test_sram_rejects_u128_access() {
    let sram = Sram::new("test-sram", 64);
    let read = sram.read(0, MemAccessSize::U128).expect_err("read u128");
    let write = sram
        .write(0, MemAccessSize::U128, 0)
        .expect_err("write u128");
    assert!(
        matches!(read, rhetsim_core::error::RhetError::InvalidAccessSize(16)),
        "{read}"
    );
    assert!(
        matches!(write, rhetsim_core::error::RhetError::InvalidAccessSize(16)),
        "{write}"
    );
}
