//! virtio-blk MMIO system description contributor.

use rhetsim_kit::error::RhetResult;
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};
use rhetsim_virtio_api::VIRTIO_MMIO_SIZE;

const DEFAULT_BASE: u64 = 0x1000_1000;

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct VirtioMmioDescriber {
    unit_id: String,
    base: u64,
    size: u64,
    irq: u32,
    irq_parent: Option<String>,
    compatibles: &'static [&'static str],
}

pub fn describer(unit: &SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> {
    let base = unit
        .window
        .map(|window| window.base)
        .unwrap_or(DEFAULT_BASE);
    let size = unit
        .window
        .and_then(|window| window.size)
        .unwrap_or(VIRTIO_MMIO_SIZE);
    Ok(Box::new(VirtioMmioDescriber {
        unit_id: unit.id.clone(),
        base,
        size,
        irq: unit.irq.unwrap_or(0),
        irq_parent: unit.irq_parent.clone(),
        compatibles: &["virtio,mmio"],
    }))
}

impl SystemDescriber for VirtioMmioDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        _ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> RhetResult<()> {
        let path = format!("/soc/virtio_mmio@{:x}", self.base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(&path, "compatible", PropValue::strings(self.compatibles))?;
        out.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(self.base, self.size)),
        )?;
        if let Some(parent) = &self.irq_parent {
            out.set_property(
                &path,
                "interrupt-parent",
                PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(parent.clone()))]),
            )?;
        }
        out.set_property(&path, "interrupts", PropValue::cells(&[self.irq]))?;
        Ok(())
    }
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    let u64_cells = |value: u64| [(value >> 32) as u32, value as u32];
    let base = u64_cells(base);
    let size = u64_cells(size);
    vec![base[0], base[1], size[0], size[1]]
}
