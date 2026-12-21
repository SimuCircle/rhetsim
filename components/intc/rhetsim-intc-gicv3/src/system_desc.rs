//! GICv3 system description contributor.

use crate::Gicv3Config;
use rhetsim_kit::config::ComponentConfig;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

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

pub fn describer(unit: &SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> {
    let value = if unit.config.is_null() {
        serde_json::json!({})
    } else {
        unit.config.clone()
    };
    let config: Gicv3Config = serde_json::from_value(value).map_err(|error| {
        RhetError::InvalidConfig(format!("GICv3 '{}': invalid config: {error}", unit.id))
    })?;
    config
        .validate()
        .map_err(|error| RhetError::InvalidConfig(format!("GICv3 '{}': {error}", unit.id)))?;
    let base = unit.window.map(|window| window.base).unwrap_or(config.base);
    Ok(Box::new(Gicv3Describer {
        unit_id: unit.id.clone(),
        base,
        num_cpus: config.num_cpus as u64,
    }))
}

impl SystemDescriber for Gicv3Describer {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> RhetResult<()> {
        let harts = ctx.harts();
        let needed = harts.len() as u64;
        if self.num_cpus < needed {
            return Err(RhetError::InvalidConfig(format!(
                "GICv3 '{}' num_cpus {} is smaller than the {needed} CPU units",
                self.unit_id, self.num_cpus
            )));
        }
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
