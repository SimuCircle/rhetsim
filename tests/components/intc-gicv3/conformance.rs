//! CK conformance suite for the ARM GICv3.

use rhetsim_component_conformance::{Conformance, DUT_BASE};
use rhetsim_intc_gicv3::gicv3_class;
use rhetsim_kit::prelude::MemAccessSize;

const GICD_CTLR: u64 = 0x0000;
const GICD_ISPENDR1: u64 = 0x0204;

#[test]
fn gicv3_conformance() {
    Conformance::new(gicv3_class().expect("GICv3 class"))
        .config(serde_json::json!({
            "num_cpus": 1,
            "num_irqs": 64,
            "base": DUT_BASE
        }))
        .case("gicd_enable", |platform| {
            platform
                .mmio_write(GICD_CTLR, MemAccessSize::U32, 1)
                .map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(GICD_CTLR, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if value != 1 {
                return Err(format!("GICD_CTLR read back {value:#x}"));
            }
            Ok(())
        })
        .case("spi_sink_pending", |platform| {
            let sink = platform.irq_sink().ok_or("GICv3 has no IrqSink view")?;
            sink.raise(32).map_err(|error| error.to_string())?;
            let pending = platform
                .mmio_read(GICD_ISPENDR1, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if pending & 1 == 0 {
                return Err(format!("SPI 32 not pending ({pending:#x})"));
            }
            sink.lower(32).map_err(|error| error.to_string())?;
            let pending = platform
                .mmio_read(GICD_ISPENDR1, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if pending & 1 != 0 {
                return Err(format!("SPI 32 still pending ({pending:#x})"));
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
