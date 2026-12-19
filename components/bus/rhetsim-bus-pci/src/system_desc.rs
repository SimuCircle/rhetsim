//! PCI host bridge system description contributor.

use crate::class::PciHostConfig;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

const PCI_INTX_LINES_PER_PORT: u32 = 4;
const PCI_ROOT_PORT_FIRST_DEV: u32 = 4;
const PCI_ROOT_PORT_STRIDE: u32 = 4;

/// Behavior metadata formats for the PCI host class.
pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct PciHostDescriber {
    unit_id: String,
    config: PciHostConfig,
}

pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    let value = if unit.config.is_null() {
        serde_json::json!({})
    } else {
        unit.config.clone()
    };
    let config: PciHostConfig = serde_json::from_value(value).map_err(|error| {
        OmniError::InvalidConfig(format!("PCI host '{}': invalid config: {error}", unit.id))
    })?;
    Ok(Box::new(PciHostDescriber {
        unit_id: unit.id.clone(),
        config,
    }))
}

impl SystemDescriber for PciHostDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let Some(parent) = ctx.primary_irq_provider() else {
            return Err(OmniError::InvalidConfig(format!(
                "PCI host '{}': no interrupt provider is available for DTB description",
                self.unit_id
            )));
        };
        let path = format!("/pci@{:x}", self.config.ecam_base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(
            &path,
            "compatible",
            PropValue::strings(&["pci-host-ecam-generic"]),
        )?;
        out.set_property(&path, "device_type", PropValue::string("pci"))?;
        out.set_property(&path, "#address-cells", PropValue::cells(&[3]))?;
        out.set_property(&path, "#size-cells", PropValue::cells(&[2]))?;
        out.set_property(&path, "#interrupt-cells", PropValue::cells(&[1]))?;
        out.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(
                self.config.ecam_base,
                self.config.ecam_size,
            )),
        )?;
        let last_bus = (self.config.ecam_size / 0x10_0000).saturating_sub(1) as u32;
        out.set_property(&path, "bus-range", PropValue::cells(&[0, last_bus]))?;
        let mmio_hi = (self.config.mmio_base >> 32) as u32;
        let mmio_lo = self.config.mmio_base as u32;
        out.set_property(
            &path,
            "ranges",
            PropValue::cells(&[
                0x0200_0000,
                mmio_hi,
                mmio_lo,
                mmio_hi,
                mmio_lo,
                (self.config.mmio_size >> 32) as u32,
                self.config.mmio_size as u32,
            ]),
        )?;
        out.set_property(
            &path,
            "interrupt-map-mask",
            PropValue::cells(&[0xffff, 0, 0, 7]),
        )?;
        let mut map = Vec::new();
        for port in 0..crate::MAX_ROOT_PORTS as u32 {
            let devfn = (PCI_ROOT_PORT_FIRST_DEV + port * PCI_ROOT_PORT_STRIDE) << 11;
            let irq_base = self.config.intx_irq_base + port * PCI_INTX_LINES_PER_PORT;
            for pin in 1..=4u32 {
                map.push(CellValue::Cell(devfn));
                map.push(CellValue::Cell(0));
                map.push(CellValue::Cell(0));
                map.push(CellValue::Cell(pin));
                map.push(CellValue::Phandle(PhandleRef::unit(parent.id.clone())));
                map.push(CellValue::Cell(irq_base + pin - 1));
            }
        }
        out.set_property(&path, "interrupt-map", PropValue::cell_refs(map))?;
        Ok(())
    }
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    let u64_cells = |value: u64| [(value >> 32) as u32, value as u32];
    let base = u64_cells(base);
    let size = u64_cells(size);
    vec![base[0], base[1], size[0], size[1]]
}
