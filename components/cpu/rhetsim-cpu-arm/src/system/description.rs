//! AArch64 CPU system description contributor (device-tree nodes).

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats, SystemDescSink, SystemDescUnit,
    SystemDescriber,
};

const CPU_COMPATIBLE: &str = "arm,cortex-a53";

struct ArmCpuDescriber {
    unit_id: String,
    hart_index: usize,
    compatible: String,
}

/// Factory for one AArch64 CPU unit describer.
pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    let hart_index = unit.hart_index.ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "AArch64 CPU '{}': unit is not an executable boot core",
            unit.id
        ))
    })?;
    let compatible = unit
        .config
        .get("cpu")
        .and_then(|value| value.as_str())
        .unwrap_or(CPU_COMPATIBLE)
        .to_string();
    Ok(Box::new(ArmCpuDescriber {
        unit_id: unit.id.clone(),
        hart_index,
        compatible,
    }))
}

/// Behavior metadata formats for the AArch64 CPU class.
pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

impl SystemDescriber for ArmCpuDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let harts = ctx.harts();
        if harts.is_empty() {
            return Err(OmniError::InvalidConfig(
                "AArch64 CPU description requires at least one executable boot core".to_string(),
            ));
        }
        let is_first = self.hart_index == 0;
        if is_first {
            out.add_node("/")?;
            out.add_node("/cpus")?;
            out.set_property("/cpus", "#address-cells", PropValue::cells(&[1]))?;
            out.set_property("/cpus", "#size-cells", PropValue::cells(&[0]))?;
        }
        let cpu_path = format!("/cpus/cpu@{}", self.hart_index);
        out.bind_unit(&self.unit_id, &cpu_path);
        out.add_node(&cpu_path)?;
        out.set_property(&cpu_path, "device_type", PropValue::string("cpu"))?;
        out.set_property(
            &cpu_path,
            "reg",
            PropValue::cells(&[self.hart_index as u32]),
        )?;
        out.set_property(&cpu_path, "status", PropValue::string("okay"))?;
        out.set_property(&cpu_path, "compatible", PropValue::string(&self.compatible))?;
        Ok(())
    }
}
