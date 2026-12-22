//! CK conformance suite for the generic PCI host bridge.

use rhetsim_bus_pci::pci_host_class;
use rhetsim_component_conformance::{Conformance, DUT_BASE};
use rhetsim_kit::prelude::MemAccessSize;

#[test]
fn pci_host_conformance() {
    Conformance::new(pci_host_class().expect("PCI host class"))
        // Keep the host windows compact so multi-instance targets at the
        // harness's 16 MiB DUT spacing do not overlap.
        .config(serde_json::json!({
            "ecam_base": DUT_BASE,
            "ecam_size": 0x10000,
            "mmio_base": DUT_BASE + 0x10000,
            "mmio_size": 0x10000
        }))
        .case("ecam_host_bridge_header", |platform| {
            let header = platform
                .mmio_read(0, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if header & 0xffff != 0x8086 {
                return Err(format!("host bridge vendor id read back {header:#x}"));
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
