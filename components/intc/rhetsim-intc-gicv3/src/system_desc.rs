//! GICv3 system description contributor.

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

const DEFAULT_BASE: u64 = 0x0800_0000;
const GICD_SIZE: u64 = 0x10000;
const GICR_STRIDE: u64 = 0x20000;

struct Gicv3Describer {
    unit_id: String,
    base: u64,
    num_cpus: u64,
}

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    let num_cpus = unit
        .config
        .get("num_cpus")
        .and_then(|value| value.as_u64())
        .unwrap_or(1);
    if num_cpus == 0 || num_cpus > 256 {
        return Err(OmniError::InvalidConfig(format!(
            "GICv3 '{}': num_cpus {num_cpus} must be in 1..=256",
            unit.id
        )));
    }
    let base = unit
        .window
        .map(|window| window.base)
        .or_else(|| unit.config.get("base").and_then(|value| value.as_u64()))
        .or_else(|| {
            unit.config
                .get("gicd_base")
                .and_then(|value| value.as_u64())
        })
        .unwrap_or(DEFAULT_BASE);
    Ok(Box::new(Gicv3Describer {
        unit_id: unit.id.clone(),
        base,
        num_cpus,
    }))
}

impl SystemDescriber for Gicv3Describer {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        _ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let path = format!("/soc/interrupt-controller@{:x}", self.base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(&path, "compatible", PropValue::string("arm,gic-v3"))?;
        let gicr_base = self.base + GICD_SIZE;
        let gicr_size = self.num_cpus * GICR_STRIDE;
        let mut reg = Vec::with_capacity(8);
        reg.extend_from_slice(&u64_cells(self.base));
        reg.extend_from_slice(&u64_cells(GICD_SIZE));
        reg.extend_from_slice(&u64_cells(gicr_base));
        reg.extend_from_slice(&u64_cells(gicr_size));
        out.set_property(&path, "reg", PropValue::cells(&reg))?;
        out.set_property(&path, "interrupt-controller", PropValue::empty())?;
        out.set_property(&path, "#interrupt-cells", PropValue::cells(&[3]))?;
        out.set_property(
            &path,
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                self.unit_id.clone(),
            ))]),
        )?;
        Ok(())
    }
}

fn u64_cells(value: u64) -> [u32; 2] {
    [(value >> 32) as u32, value as u32]
}
