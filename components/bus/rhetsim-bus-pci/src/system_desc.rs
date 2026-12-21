//! PCI host bridge system description contributor.

use crate::class::PciHostConfig;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

const PCI_INTX_LINES_PER_PORT: u32 = 4;

/// Behavior metadata formats for the PCI host class.
pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct PciHostDescriber {
    unit_id: String,
    config: PciHostConfig,
}

pub fn describer(unit: &SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> {
    let value = if unit.config.is_null() {
        serde_json::json!({})
    } else {
        unit.config.clone()
    };
    let config: PciHostConfig = serde_json::from_value(value).map_err(|error| {
        RhetError::InvalidConfig(format!("PCI host '{}': invalid config: {error}", unit.id))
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
    ) -> RhetResult<()> {
        let Some(parent) = ctx.primary_irq_provider() else {
            return Err(RhetError::InvalidConfig(format!(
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
        // PCI legacy INTx uses one cell (the INTA..INTD pin number); the
        // parent controller's own #interrupt-cells determines the length of
        // each entry's parent specifier in interrupt-map.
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
        let mut ranges = Vec::with_capacity(14);
        let mmio_end = self
            .config
            .mmio_base
            .checked_add(self.config.mmio_size)
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "PCI host '{}': MMIO window overflows u64",
                    self.unit_id
                ))
            })?;
        let mmio_flags = if mmio_end > 0x1_0000_0000u64 {
            0x0300_0000 // 64-bit non-prefetchable memory
        } else {
            0x0200_0000 // 32-bit non-prefetchable memory
        };
        let mmio_hi = (self.config.mmio_base >> 32) as u32;
        let mmio_lo = self.config.mmio_base as u32;
        ranges.extend_from_slice(&[
            mmio_flags,
            mmio_hi,
            mmio_lo,
            mmio_hi,
            mmio_lo,
            (self.config.mmio_size >> 32) as u32,
            self.config.mmio_size as u32,
        ]);
        if let (Some(base), Some(size)) = (self.config.mmio64_base, self.config.mmio64_size) {
            let base_hi = (base >> 32) as u32;
            let base_lo = base as u32;
            ranges.extend_from_slice(&[
                0x4300_0000, // 64-bit prefetchable memory
                base_hi,
                base_lo,
                base_hi,
                base_lo,
                (size >> 32) as u32,
                size as u32,
            ]);
        }
        out.set_property(&path, "ranges", PropValue::cells(&ranges))?;
        out.set_property(
            &path,
            "interrupt-map-mask",
            PropValue::cells(&[0xf800, 0, 0, 7]),
        )?;
        let parent_spec = ctx.interrupt_spec_for(&parent.id);
        let mut map = Vec::new();
        for (port_index, dev) in crate::ROOT_PORT_DEVICES.iter().enumerate() {
            let devfn = u32::from(*dev) << 11;
            let irq_base = self.config.intx_irq_base + port_index as u32 * PCI_INTX_LINES_PER_PORT;
            for pin in 1..=4u32 {
                map.push(CellValue::Cell(devfn));
                map.push(CellValue::Cell(0));
                map.push(CellValue::Cell(0));
                map.push(CellValue::Cell(pin));
                map.push(CellValue::Phandle(PhandleRef::unit(parent.id.clone())));
                for cell in parent_spec.encode(irq_base + pin - 1) {
                    map.push(CellValue::Cell(cell));
                }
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
