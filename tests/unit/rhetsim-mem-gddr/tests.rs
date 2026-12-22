use rhetsim_core::mem::MemTarget;
use rhetsim_core::unit::Unit;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_mem_gddr::*;

#[test]
fn test_gddr_read_write_u32() {
    let gddr = Gddr::new("test-gddr", 4096);
    gddr.write(0, MemAccessSize::U32, 0xDEADBEEF).unwrap();
    assert_eq!(gddr.read(0, MemAccessSize::U32).unwrap(), 0xDEADBEEF);
}

#[test]
fn test_gddr_read_write_u8() {
    let gddr = Gddr::new("test-gddr", 4096);
    gddr.write(10, MemAccessSize::U8, 0x42).unwrap();
    assert_eq!(gddr.read(10, MemAccessSize::U8).unwrap(), 0x42);
}

#[test]
fn test_gddr_read_write_u64() {
    let gddr = Gddr::new("test-gddr", 4096);
    gddr.write(8, MemAccessSize::U64, 0x0123456789ABCDEF)
        .unwrap();
    assert_eq!(
        gddr.read(8, MemAccessSize::U64).unwrap(),
        0x0123456789ABCDEF
    );
}

#[test]
fn test_gddr_bulk() {
    let gddr = Gddr::new("test-gddr", 4096);
    let src = b"Hello, GDDR!";
    gddr.write_bulk(100, src).unwrap();
    let mut dst = vec![0u8; src.len()];
    gddr.read_bulk(100, &mut dst).unwrap();
    assert_eq!(&dst, src);
}

#[test]
fn test_gddr_out_of_bounds() {
    let gddr = Gddr::new("test-gddr", 16);
    assert!(gddr.write(15, MemAccessSize::U32, 0).is_err());
    assert!(gddr.read(15, MemAccessSize::U32).is_err());
}

#[test]
fn test_gddr_reset() {
    let mut gddr = Gddr::new("test-gddr", 4096);
    gddr.write(0, MemAccessSize::U32, 0xDEADBEEF).unwrap();
    gddr.reset().unwrap();
    assert_eq!(gddr.read(0, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn test_gddr_with_base() {
    let gddr = Gddr::with_base("test-gddr", 4096, 0x8000_0000);
    assert_eq!(gddr.base(), 0x8000_0000);
    assert_eq!(gddr.size(), 4096);
}

#[test]
fn test_gddr_timing_params() {
    let gddr = Gddr::new("g0", 1024).with_timing(16, 896);
    assert_eq!(gddr.channels(), 16);
    assert_eq!(gddr.bandwidth_gbps(), 896);
}

#[test]
fn test_gddr_default_timing() {
    let gddr = Gddr::new("g0", 1024);
    assert_eq!(gddr.channels(), 8);
    assert_eq!(gddr.bandwidth_gbps(), 448);
}

#[test]
fn test_gddr_kind() {
    let gddr = Gddr::new("g0", 1024);
    assert_eq!(gddr.kind(), "rhetsim-mem-gddr");
}

#[test]
fn test_gddr_rejects_u128_access() {
    let gddr = Gddr::new("test-gddr", 64);
    let read = gddr.read(0, MemAccessSize::U128).expect_err("read u128");
    let write = gddr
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

#[test]
fn checked_bounds_reject_large_offsets_without_panicking() {
    let mem = Gddr::with_base("test-gddr", 64, 0x8000_0000);
    for offset in [u64::MAX, u64::MAX - 3, u64::MAX - 7, 1 << 63] {
        assert!(mem.read(offset, MemAccessSize::U64).is_err());
        assert!(mem.write(offset, MemAccessSize::U64, 1).is_err());
        let mut buf = [0u8; 8];
        assert!(mem.read_bulk(offset, &mut buf).is_err());
        assert!(mem.write_bulk(offset, &buf).is_err());
    }
}
