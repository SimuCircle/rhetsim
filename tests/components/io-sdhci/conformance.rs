//! CK conformance suite for the SDHCI host controller.

use rhetsim_component_conformance::{Conformance, DUT_BASE};
use rhetsim_io_sdhci::{sdhci_class, SDHCI_CAPABILITIES};
use rhetsim_kit::prelude::MemAccessSize;

#[test]
fn sdhci_conformance() {
    Conformance::new(sdhci_class().expect("SDHCI class"))
        .config(serde_json::json!({ "base": DUT_BASE }))
        .case("capabilities_readable", |platform| {
            let caps = platform
                .mmio_read(SDHCI_CAPABILITIES, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if caps == 0 {
                return Err("SDHCI capabilities read back zero".to_string());
            }
            platform
                .mmio_write(0x04, MemAccessSize::U32, 0x0000_0200)
                .map_err(|error| error.to_string())?;
            let block_size = platform
                .mmio_read(0x04, MemAccessSize::U32)
                .map_err(|error| error.to_string())?
                & 0x0fff;
            if block_size != 0x0200 {
                return Err(format!("SDHCI block size read back {block_size:#x}"));
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
