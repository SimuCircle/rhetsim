//! CK conformance suite for the RISC-V CLINT.

use rhetsim_component_conformance::{Conformance, DUT_BASE};
use rhetsim_intc_clint::{clint_class, MSIP_BASE, MTIME_OFFSET};
use rhetsim_kit::prelude::MemAccessSize;

#[test]
fn clint_conformance() {
    Conformance::new(clint_class().expect("CLINT class"))
        .config(serde_json::json!({"num_harts": 1, "base": DUT_BASE}))
        .case("mtime_roundtrip", |platform| {
            platform
                .mmio_write(MTIME_OFFSET, MemAccessSize::U64, 0x1234_5678_9ABC_DEF0)
                .map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(MTIME_OFFSET, MemAccessSize::U64)
                .map_err(|error| error.to_string())?;
            if value != 0x1234_5678_9ABC_DEF0 {
                return Err(format!("mtime read back {value:#x}"));
            }
            Ok(())
        })
        .case("irq_sink_msip", |platform| {
            let sink = platform.irq_sink().ok_or("CLINT has no IrqSink view")?;
            sink.raise(0).map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(MSIP_BASE, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if value & 1 == 0 {
                return Err(format!("MSIP read back {value:#x} after raise"));
            }
            sink.lower(0).map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(MSIP_BASE, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if value & 1 != 0 {
                return Err(format!("MSIP read back {value:#x} after lower"));
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
