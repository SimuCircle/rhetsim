use rhetsim_core::mem::MemTarget;
use rhetsim_io_rng::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn data_register_changes_on_every_read() {
    let rng = Rng::new("trng0", 0x9121_3000);
    let first = rng.read(TRNG_DATA_OFFSET, MemAccessSize::U32).unwrap();
    let second = rng.read(TRNG_DATA_OFFSET, MemAccessSize::U32).unwrap();
    assert_ne!(first, second);
    assert!(first <= u32::MAX as u64);
}

#[test]
fn other_registers_read_as_zero() {
    let rng = Rng::new("trng0", 0x9121_3000);
    assert_eq!(rng.read(0, MemAccessSize::U32).unwrap(), 0);
}
