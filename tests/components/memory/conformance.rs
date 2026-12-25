//! CK conformance suites for memory component classes.

use rhetsim_component_conformance::{Conformance, TestPlatform, DUT_BASE};
use rhetsim_kit::prelude::MemAccessSize;
use rhetsim_mem_dram::dram_class;
use rhetsim_mem_gddr::gddr_class;
use rhetsim_mem_sram::sram_class;

fn config() -> serde_json::Value {
    serde_json::json!({"size": 0x1000, "base": DUT_BASE})
}

fn reset_zeroes_memory(platform: &TestPlatform) -> Result<(), String> {
    platform
        .mmio_write(0x10, MemAccessSize::U32, 0xDEAD_BEEF)
        .map_err(|error| error.to_string())?;
    platform.reset().map_err(|error| error.to_string())?;
    let word = platform
        .mmio_read(0x10, MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if word != 0 {
        return Err(format!("reset left {word:#x} at offset 0x10"));
    }
    Ok(())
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
        .case("reset_zeroes", reset_zeroes_memory)
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn sram_conformance() {
    Conformance::new(sram_class().expect("SRAM class"))
        .config(config())
        .case("memory_roundtrip", memory_roundtrip)
        .case("reset_zeroes", reset_zeroes_memory)
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn gddr_conformance() {
    Conformance::new(gddr_class().expect("GDDR class"))
        .config(config())
        .case("memory_roundtrip", memory_roundtrip)
        .case("reset_zeroes", reset_zeroes_memory)
        .run_with_evidence()
        .assert_ok();
}

fn factory_rejects_oversized_memory() {
    use rhetsim_kit::backend::timing::FidelityLevel;
    use rhetsim_kit::class::ComponentFactory;
    use rhetsim_kit::{ComponentBuildCtx, DomainPath};
    use rhetsim_mem_dram::dram_class;
    use rhetsim_mem_gddr::gddr_class;
    use rhetsim_mem_sram::sram_class;

    let domain = DomainPath::root();
    let id = rhetsim_kit::unit::UnitId::new("mem0");
    let config = serde_json::json!({
        "size": rhetsim_kit::behavior::MAX_MEMORY_SIZE_BYTES + 1,
        "base": DUT_BASE,
    });
    for class in [
        dram_class().expect("DRAM class"),
        sram_class().expect("SRAM class"),
        gddr_class().expect("GDDR class"),
    ] {
        let ComponentFactory::Unit(factory) = &class.factory else {
            panic!("{} is not a unit factory", class.kind);
        };
        let ctx = ComponentBuildCtx {
            id: &id,
            domain: &domain,
            kind: &class.kind,
            config: &config,
            backend: Default::default(),
            timing: Default::default(),
            fidelity: FidelityLevel::Functional,
            manifest_dir: std::path::Path::new("."),
            boot: None,
            mem_bus: None,
            world: Default::default(),
            function_reset: None,
            clock: None,
            timeline: None,
            trace_sink: None,
            services: Default::default(),
        };
        let error = match factory(&ctx) {
            Ok(_) => panic!("{} accepted an oversized memory", class.kind),
            Err(error) => error,
        };
        assert!(error.to_string().contains("exceeds the maximum"), "{error}");
    }
}

#[test]
fn memory_factories_reject_oversized_allocations() {
    factory_rejects_oversized_memory();
}
