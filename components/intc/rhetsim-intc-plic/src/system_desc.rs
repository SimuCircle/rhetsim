//! RISC-V PLIC system description contributor.

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

const DEFAULT_BASE: u64 = 0x0C00_0000;
const DEFAULT_SIZE: u64 = 0x0400_0000;

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct PlicDescriber {
    unit_id: String,
    base: u64,
    size: u64,
    num_sources: u32,
    num_contexts: u32,
}

pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    let config_num_sources = unit
        .config
        .get("num_sources")
        .and_then(|value| value.as_u64())
        .unwrap_or(64);
    let num_sources = u32::try_from(config_num_sources)
        .map_err(|_| OmniError::InvalidConfig("PLIC num_sources does not fit u32".to_string()))?;
    let num_contexts = unit
        .config
        .get("num_contexts")
        .and_then(|value| value.as_u64())
        .unwrap_or(2);
    let num_contexts = u32::try_from(num_contexts)
        .map_err(|_| OmniError::InvalidConfig("PLIC num_contexts does not fit u32".to_string()))?;
    let base = unit
        .window
        .map(|window| window.base)
        .or_else(|| unit.config.get("base").and_then(|value| value.as_u64()))
        .unwrap_or(DEFAULT_BASE);
    let size = unit
        .window
        .and_then(|window| window.size)
        .unwrap_or(DEFAULT_SIZE);
    Ok(Box::new(PlicDescriber {
        unit_id: unit.id.clone(),
        base,
        size,
        num_sources,
        num_contexts,
    }))
}

impl SystemDescriber for PlicDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let harts = ctx.harts();
        let needed = (harts.len() as u32).saturating_mul(2);
        if self.num_contexts < needed {
            return Err(OmniError::InvalidConfig(format!(
                "PLIC num_contexts {} is smaller than 2 x {} harts",
                self.num_contexts,
                harts.len()
            )));
        }
        let path = format!("/soc/interrupt-controller@{:x}", self.base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(&path, "compatible", PropValue::string("riscv,plic0"))?;
        out.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(self.base, self.size)),
        )?;
        out.set_property(&path, "interrupt-controller", PropValue::empty())?;
        out.set_property(&path, "#address-cells", PropValue::cells(&[0]))?;
        out.set_property(&path, "#interrupt-cells", PropValue::cells(&[1]))?;
        out.set_property(&path, "riscv,ndev", PropValue::cells(&[self.num_sources]))?;
        out.set_property(
            &path,
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                self.unit_id.clone(),
            ))]),
        )?;
        let mut irqs = Vec::with_capacity(harts.len() * 4);
        for hart in &harts {
            let intc = PhandleRef::node(hart.id.clone(), "interrupt-controller");
            irqs.push(CellValue::Phandle(intc.clone()));
            irqs.push(CellValue::Cell(11));
            irqs.push(CellValue::Phandle(intc));
            irqs.push(CellValue::Cell(9));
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
