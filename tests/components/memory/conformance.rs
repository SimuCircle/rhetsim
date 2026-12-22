//! CK conformance suites for memory component classes.

use rhetsim_component_conformance::{Conformance, TestPlatform, DUT_BASE};
use rhetsim_kit::prelude::MemAccessSize;
use rhetsim_mem_dram::dram_class;
use rhetsim_mem_gddr::gddr_class;
use rhetsim_mem_sram::sram_class;

fn config() -> serde_json::Value {
    serde_json::json!({"size": 0x1000, "base": DUT_BASE})
}

fn memory_roundtrip(platform: &TestPlatform) -> Result<(), String> {
    platform
        .mmio_write(0x10, MemAccessSize::U32, 0xDEAD_BEEF)
        .map_err(|error| error.to_string())?;
    let word = platform
        .mmio_read(0x10, MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if word != 0xDEAD_BEEF {
        return Err(format!("U32 read back {word:#x}"));
    }
    platform
        .mmio_write(0x80, MemAccessSize::U64, 0x0123_4567_89AB_CDEF)
        .map_err(|error| error.to_string())?;
    let wide = platform
        .mmio_read(0x80, MemAccessSize::U64)
        .map_err(|error| error.to_string())?;
    if wide != 0x0123_4567_89AB_CDEF {
        return Err(format!("U64 read back {wide:#x}"));
    }
    Ok(())
}

#[test]
fn dram_conformance() {
    Conformance::new(dram_class().expect("DRAM class"))
        .config(config())
        .case("memory_roundtrip", memory_roundtrip)
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn sram_conformance() {
    Conformance::new(sram_class().expect("SRAM class"))
        .config(config())
        .case("memory_roundtrip", memory_roundtrip)
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn gddr_conformance() {
    Conformance::new(gddr_class().expect("GDDR class"))
        .config(config())
        .case("memory_roundtrip", memory_roundtrip)
        .run_with_evidence()
        .assert_ok();
}
