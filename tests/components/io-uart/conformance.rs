//! CK conformance suite for the 16550 UART.

use rhetsim_component_conformance::Conformance;
use rhetsim_io_uart::uart_class;
use rhetsim_kit::prelude::MemAccessSize;

#[test]
fn uart_conformance() {
    Conformance::new(uart_class().expect("UART class"))
        .config(serde_json::json!({"reg_shift": 0}))
        .case("mmio_scratch", |platform| {
            platform
                .mmio_write(0x07, MemAccessSize::U8, 0x5a)
                .map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(0x07, MemAccessSize::U8)
                .map_err(|error| error.to_string())?;
            if value != 0x5a {
                return Err(format!("SCR read back {value:#x}"));
            }
            Ok(())
        })
        .case("irq_rx", |platform| {
            let unit = platform.unit("dev0").ok_or("DUT missing")?;
            let console = {
                let guard = unit.lock().map_err(|_| "DUT mutex poisoned")?;
                guard
                    .capability_owned::<rhetsim_kit::unit::ConsoleIoCapability>()
                    .ok_or("UART has no console view")?
            };
            console.push_input(b"x");
            platform
                .mmio_write(0x01, MemAccessSize::U8, 0x01)
                .map_err(|error| error.to_string())?;
            let irq = platform.irq().ok_or("IRQ recorder missing")?;
            if !irq.is_asserted() {
                return Err("UART IRQ was not asserted".to_string());
            }
            platform
                .mmio_read(0x00, MemAccessSize::U8)
                .map_err(|error| error.to_string())?;
            if irq.is_asserted() {
                return Err("UART IRQ stayed asserted after the RX pop".to_string());
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
