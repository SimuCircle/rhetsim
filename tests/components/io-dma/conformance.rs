//! CK conformance suite for the DMA engine component class.

use rhetsim_component_conformance::{Conformance, DUT_BASE};
use rhetsim_io_dma::dma_class;
use rhetsim_kit::prelude::MemAccessSize;

#[test]
fn dma_conformance() {
    Conformance::new(dma_class().expect("DMA class"))
        .config(serde_json::json!({ "base": DUT_BASE }))
        .case("register_roundtrip", |platform| {
            platform
                .mmio_write(0x08, MemAccessSize::U64, 0x1234_5678)
                .map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(0x08, MemAccessSize::U64)
                .map_err(|error| error.to_string())?;
            if value != 0x1234_5678 {
                return Err(format!("DST_ADDR read back {value:#x}"));
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
