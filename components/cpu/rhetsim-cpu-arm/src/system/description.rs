//! AArch64 CPU system description contributor (device-tree nodes).

use crate::isa::profile::ArmProfileTable;
use crate::system::config::{ArmCpuConfig, DEFAULT_MEM_BASE, SPIN_TABLE_HART_STRIDE};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};
use std::sync::Arc;

struct ArmCpuDescriber {
    unit_id: String,
    hart_index: usize,
    compatible: String,
    enable_method: String,
    spin_table_base: u64,
}

/// Factory for one AArch64 CPU unit describer using the built-in profiles.
pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    describer_with_profiles(unit, Arc::new(ArmProfileTable::builtin()))
}

/// Factory for one AArch64 CPU unit describer using a component profile table.
pub fn describer_with_profiles(
    unit: &SystemDescUnit,
    profiles: Arc<ArmProfileTable>,
) -> OmniResult<Box<dyn SystemDescriber>> {
    let hart_index = unit.hart_index.ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "AArch64 CPU '{}': unit is not an executable boot core",
            unit.id
        ))
    })?;
    let config = ArmCpuConfig::from_json_with_profiles(&unit.config, &profiles)
        .map_err(OmniError::InvalidConfig)?;
    let compatible = config
        .resolved_compatible_from(&profiles)
        .map_err(OmniError::InvalidConfig)?;
    let mem_base = config.resolved_mem_base(DEFAULT_MEM_BASE);
    Ok(Box::new(ArmCpuDescriber {
        unit_id: unit.id.clone(),
        hart_index,
        compatible,
        enable_method: config.resolved_enable_method().to_string(),
        spin_table_base: config.resolved_spin_table_addr(mem_base),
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
            out.set_property("/", "compatible", PropValue::string("arm,virt"))?;
            out.add_node("/soc")?;
            out.set_property("/soc", "#address-cells", PropValue::cells(&[2]))?;
            out.set_property("/soc", "#size-cells", PropValue::cells(&[2]))?;
            out.set_property("/soc", "compatible", PropValue::string("simple-bus"))?;
            out.set_property("/soc", "ranges", PropValue::empty())?;
            out.add_node("/cpus")?;
            out.set_property("/cpus", "#address-cells", PropValue::cells(&[1]))?;
            out.set_property("/cpus", "#size-cells", PropValue::cells(&[0]))?;

            if let Some(provider) = ctx.primary_irq_provider() {
                out.add_node("/timer")?;
                out.set_property("/timer", "compatible", PropValue::string("arm,armv8-timer"))?;
                out.set_property("/timer", "always-on", PropValue::empty())?;
                out.set_property(
                    "/timer",
                    "interrupt-parent",
                    PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                        provider.id.clone(),
                    ))]),
                )?;
                // GIC PPI numbers are relative to INTID 16: 13=29 (secure
                // physical), 14=30 (non-secure EL1 physical), 11=27 (virtual),
                // 10=26 (hypervisor).
                out.set_property(
                    "/timer",
                    "interrupts",
                    PropValue::cells(&[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4]),
                )?;
            }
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
        out.set_property(
            &cpu_path,
            "enable-method",
            PropValue::string(&self.enable_method),
        )?;
        if self.enable_method == "spin-table" {
            let release = self
                .spin_table_base
                .wrapping_add(self.hart_index as u64 * SPIN_TABLE_HART_STRIDE);
            let cells = [(release >> 32) as u32, release as u32];
            out.set_property(&cpu_path, "cpu-release-addr", PropValue::cells(&cells))?;
        }
        Ok(())
    }
}
