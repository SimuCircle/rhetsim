//! 16550 UART system description contributor.

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};
use rhetsim_kit::ComponentRole;

const DEFAULT_BASE: u64 = 0x1000_0000;
const DEFAULT_SIZE: u64 = 0x100;
const CLOCK_FREQUENCY: u32 = 3_686_400;
const DEFAULT_IRQ: u32 = 10;

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct UartDescriber {
    unit_id: String,
    base: u64,
    size: u64,
    reg_shift: u32,
    irq: u32,
    irq_parent: Option<String>,
    irq_cells: u32,
}

pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    let reg_shift = unit
        .config
        .get("reg_shift")
        .and_then(|value| value.as_u64())
        .map(|value| {
            u32::try_from(value).map_err(|_| {
                OmniError::InvalidConfig(format!("UART '{}': reg_shift does not fit u32", unit.id))
            })
        })
        .transpose()?
        .unwrap_or(0);
    let base = unit
        .window
        .map(|window| window.base)
        .or_else(|| unit.config.get("base").and_then(|value| value.as_u64()))
        .unwrap_or(DEFAULT_BASE);
    let size = unit
        .window
        .and_then(|window| window.size)
        .unwrap_or(DEFAULT_SIZE);
    Ok(Box::new(UartDescriber {
        unit_id: unit.id.clone(),
        base,
        size,
        reg_shift,
        irq: unit.irq.unwrap_or(DEFAULT_IRQ),
        irq_parent: unit.irq_parent.clone(),
        irq_cells: unit
            .config
            .get("irq_cells")
            .and_then(|value| value.as_u64())
            .map(|value| value as u32)
            .unwrap_or(1),
    }))
}

impl SystemDescriber for UartDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let path = format!("/soc/serial@{:x}", self.base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(&path, "compatible", PropValue::string("ns16550a"))?;
        out.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(self.base, self.size)),
        )?;
        out.set_property(
            &path,
            "clock-frequency",
            PropValue::cells(&[CLOCK_FREQUENCY]),
        )?;
        if let Some(parent) = &self.irq_parent {
            out.set_property(
                &path,
                "interrupt-parent",
                PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(parent.clone()))]),
            )?;
        }
        if self.irq_cells == 3 {
            // GIC-style interrupt specifier derived from the controller INTID:
            // SPI (0) / PPI (1) / SGI (2), local number, level-high (4).
            let (kind, number) = if self.irq >= 32 {
                (0, self.irq - 32)
            } else if self.irq >= 16 {
                (1, self.irq - 16)
            } else {
                (2, self.irq)
            };
            out.set_property(&path, "interrupts", PropValue::cells(&[kind, number, 4]))?;
        } else {
            out.set_property(&path, "interrupts", PropValue::cells(&[self.irq]))?;
        }
        out.set_property(&path, "reg-shift", PropValue::cells(&[self.reg_shift]))?;
        let reg_width = if self.reg_shift > 0 { 4 } else { 1 };
        out.set_property(&path, "reg-io-width", PropValue::cells(&[reg_width]))?;
        let first_console = ctx
            .units
            .iter()
            .find(|unit| unit.has_role(ComponentRole::Console))
            .map(|unit| unit.id == self.unit_id)
            .unwrap_or(false);
        if first_console {
            out.add_node("/chosen")?;
            out.set_property(
                "/chosen",
                "stdout-path",
                PropValue::string(format!("/soc/serial@{:x}", self.base)),
            )?;
        }
        Ok(())
    }
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    let u64_cells = |value: u64| [(value >> 32) as u32, value as u32];
    let base = u64_cells(base);
    let size = u64_cells(size);
    vec![base[0], base[1], size[0], size[1]]
}
