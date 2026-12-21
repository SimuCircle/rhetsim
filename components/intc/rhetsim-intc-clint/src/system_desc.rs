//! RISC-V CLINT system description contributor.

use crate::ClintConfig;
use rhetsim_kit::config::ComponentConfig;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

const DEFAULT_SIZE: u64 = 0x1_0000;

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct ClintDescriber {
    unit_id: String,
    base: u64,
    size: u64,
    num_harts: u64,
}

pub fn describer(unit: &SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> {
    let value = if unit.config.is_null() {
        serde_json::json!({})
    } else {
        unit.config.clone()
    };
    let config: ClintConfig = serde_json::from_value(value).map_err(|error| {
        RhetError::InvalidConfig(format!("CLINT '{}': invalid config: {error}", unit.id))
    })?;
    config
        .validate()
        .map_err(|error| RhetError::InvalidConfig(format!("CLINT '{}': {error}", unit.id)))?;
    let base = unit.window.map(|window| window.base).unwrap_or(config.base);
    let size = unit
        .window
        .and_then(|window| window.size)
        .unwrap_or(DEFAULT_SIZE);
    Ok(Box::new(ClintDescriber {
        unit_id: unit.id.clone(),
        base,
        size,
        num_harts: config.num_harts as u64,
    }))
}

impl SystemDescriber for ClintDescriber {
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
        if self.num_harts < needed {
            return Err(RhetError::InvalidConfig(format!(
                "CLINT num_harts {} is smaller than the {needed} CPU units",
                self.num_harts
            )));
        }
        let path = format!("/soc/clint@{:x}", self.base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(&path, "compatible", PropValue::string("riscv,clint0"))?;
        out.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(self.base, self.size)),
        )?;
        let mut irqs = Vec::with_capacity(harts.len() * 4);
        for hart in &harts {
            let intc = PhandleRef::node(hart.id.clone(), "interrupt-controller");
            irqs.push(CellValue::Phandle(intc.clone()));
            irqs.push(CellValue::Cell(3));
            irqs.push(CellValue::Phandle(intc));
            irqs.push(CellValue::Cell(7));
        }
        out.set_property(&path, "interrupts-extended", PropValue::cell_refs(irqs))?;
        Ok(())
    }
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    let u64_cells = |value: u64| [(value >> 32) as u32, value as u32];
    let base = u64_cells(base);
    let size = u64_cells(size);
    vec![base[0], base[1], size[0], size[1]]
}
