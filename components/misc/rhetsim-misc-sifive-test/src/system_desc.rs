//! SiFive test finisher system description contributor.

use rhetsim_kit::error::RhetResult;
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};

const SIFIVE_TEST_POWEROFF: u32 = 0x5555;
const SIFIVE_TEST_REBOOT: u32 = 0x7777;

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

struct SiFiveTestDescriber {
    unit_id: String,
    base: u64,
    size: u64,
}

pub fn describer(unit: &SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> {
    let base = unit
        .window
        .map(|window| window.base)
        .or_else(|| unit.config.get("base").and_then(|value| value.as_u64()))
        .unwrap_or(crate::SIFIVE_TEST_BASE);
    let size = unit
        .window
        .and_then(|window| window.size)
        .unwrap_or(crate::SIFIVE_TEST_SIZE);
    Ok(Box::new(SiFiveTestDescriber {
        unit_id: unit.id.clone(),
        base,
        size,
    }))
}

impl SystemDescriber for SiFiveTestDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        _ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> RhetResult<()> {
        let path = format!("/test@{:x}", self.base);
        out.bind_unit(&self.unit_id, &path);
        out.add_node(&path)?;
        out.set_property(
            &path,
            "compatible",
            PropValue::strings(&["sifive,test1", "sifive,test0", "syscon"]),
        )?;
        out.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(self.base, self.size)),
        )?;
        let reference = PhandleRef::unit(self.unit_id.clone());
        out.set_property(
            &path,
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(reference.clone())]),
        )?;

        out.add_node("/poweroff")?;
        out.set_property(
            "/poweroff",
            "compatible",
            PropValue::string("syscon-poweroff"),
        )?;
        out.set_property(
            "/poweroff",
            "regmap",
            PropValue::cell_refs(vec![CellValue::Phandle(reference.clone())]),
        )?;
        out.set_property("/poweroff", "offset", PropValue::cells(&[0]))?;
        out.set_property(
            "/poweroff",
            "value",
            PropValue::cells(&[SIFIVE_TEST_POWEROFF]),
        )?;

        out.add_node("/reboot")?;
        out.set_property("/reboot", "compatible", PropValue::string("syscon-reboot"))?;
        out.set_property(
            "/reboot",
            "regmap",
            PropValue::cell_refs(vec![CellValue::Phandle(reference)]),
        )?;
        out.set_property("/reboot", "offset", PropValue::cells(&[0]))?;
        out.set_property("/reboot", "value", PropValue::cells(&[SIFIVE_TEST_REBOOT]))?;
        Ok(())
    }
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    let u64_cells = |value: u64| [(value >> 32) as u32, value as u32];
    let base = u64_cells(base);
    let size = u64_cells(size);
    vec![base[0], base[1], size[0], size[1]]
}
