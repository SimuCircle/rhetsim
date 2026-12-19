//! RISC-V CPU system description contributor (device-tree nodes).

use crate::isa::profile::RiscvProfileTable;
use crate::system::config::RiscvCpuConfig;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber,
};
use std::sync::Arc;

const TIMEBASE_FREQUENCY: u32 = 10_000_000;
const CPU_COMPATIBLE: &str = "riscv-virtio";

struct RiscvCpuDescriber {
    unit_id: String,
    hart_index: usize,
    config: serde_json::Value,
    profiles: Arc<RiscvProfileTable>,
}

/// Factory for one RISC-V CPU unit describer using the built-in profiles.
pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    describer_with_profiles(unit, Arc::new(RiscvProfileTable::builtin()))
}

/// Factory for one RISC-V CPU unit describer using a component profile table.
pub fn describer_with_profiles(
    unit: &SystemDescUnit,
    profiles: Arc<RiscvProfileTable>,
) -> OmniResult<Box<dyn SystemDescriber>> {
    let hart_index = unit.hart_index.ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "RISC-V CPU '{}': unit is not an executable boot core",
            unit.id
        ))
    })?;
    Ok(Box::new(RiscvCpuDescriber {
        unit_id: unit.id.clone(),
        hart_index,
        config: unit.config.clone(),
        profiles,
    }))
}

/// Behavior metadata formats for the RISC-V CPU class.
pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

impl SystemDescriber for RiscvCpuDescriber {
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
                "RISC-V CPU description requires at least one executable boot core".to_string(),
            ));
        }
        let sockets = cpu_sockets(&harts)?;
        let is_first = self.hart_index == 0;
        if is_first {
            out.add_node("/")?;
            out.set_property("/", "compatible", PropValue::string(CPU_COMPATIBLE))?;
            out.add_node("/cpus")?;
            out.set_property("/cpus", "#address-cells", PropValue::cells(&[1]))?;
            out.set_property("/cpus", "#size-cells", PropValue::cells(&[0]))?;
            out.set_property(
                "/cpus",
                "timebase-frequency",
                PropValue::cells(&[TIMEBASE_FREQUENCY]),
            )?;
            out.add_node("/soc")?;
            out.set_property("/soc", "#address-cells", PropValue::cells(&[2]))?;
            out.set_property("/soc", "#size-cells", PropValue::cells(&[2]))?;
            out.set_property("/soc", "compatible", PropValue::string("simple-bus"))?;
            out.set_property("/soc", "ranges", PropValue::empty())?;
        }

        let config = RiscvCpuConfig::from_json_with_profiles(&self.config, &self.profiles)
            .map_err(OmniError::InvalidConfig)?;
        let profile = config
            .resolved_profile(&self.profiles)
            .map_err(OmniError::InvalidConfig)?;
        let isa = profile.dts_isa.clone();
        let index = self.hart_index;
        let cpu_path = format!("/cpus/cpu@{index}");
        out.bind_unit(&self.unit_id, &cpu_path);
        out.add_node(&cpu_path)?;
        out.set_property(&cpu_path, "device_type", PropValue::string("cpu"))?;
        out.set_property(&cpu_path, "reg", PropValue::cells(&[index as u32]))?;
        out.set_property(&cpu_path, "status", PropValue::string("okay"))?;
        out.set_property(&cpu_path, "compatible", PropValue::string("riscv"))?;
        out.set_property(&cpu_path, "riscv,isa", PropValue::string(isa))?;
        out.set_property(&cpu_path, "mmu-type", PropValue::string("riscv,sv39"))?;
        if sockets.is_some() {
            out.set_property(
                &cpu_path,
                "phandle",
                PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                    self.unit_id.clone(),
                ))]),
            )?;
        }

        let intc_path = format!("{cpu_path}/interrupt-controller");
        out.bind_node(&self.unit_id, "interrupt-controller", &intc_path);
        out.add_node(&intc_path)?;
        out.set_property(&intc_path, "#address-cells", PropValue::cells(&[0]))?;
        out.set_property(&intc_path, "#interrupt-cells", PropValue::cells(&[1]))?;
        out.set_property(&intc_path, "interrupt-controller", PropValue::empty())?;
        out.set_property(
            &intc_path,
            "compatible",
            PropValue::string("riscv,cpu-intc"),
        )?;
        out.set_property(
            &intc_path,
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::node(
                self.unit_id.clone(),
                "interrupt-controller",
            ))]),
        )?;

        if is_first {
            if let Some(sockets) = &sockets {
                let phandles = harts
                    .iter()
                    .map(|hart| PhandleRef::unit(hart.id.clone()))
                    .collect::<Vec<_>>();
                add_cpu_map(out, sockets, &phandles)?;
            }
        }
        Ok(())
    }
}

fn cpu_sockets(harts: &[&SystemDescUnit]) -> OmniResult<Option<Vec<u32>>> {
    let mut sockets = Vec::with_capacity(harts.len());
    let mut unassigned = Vec::new();
    for unit in harts {
        match unit.config.get("socket") {
            None | Some(serde_json::Value::Null) => {
                sockets.push(None);
                unassigned.push(unit.id.as_str());
            }
            Some(value) => {
                let socket = value.as_u64().ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "CPU unit '{}' has a 'socket' value that is not an unsigned integer",
                        unit.id
                    ))
                })?;
                let socket = u32::try_from(socket).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "CPU unit '{}' has a 'socket' value that does not fit u32",
                        unit.id
                    ))
                })?;
                sockets.push(Some(socket));
            }
        }
    }
    if unassigned.len() == harts.len() {
        return Ok(None);
    }
    if let Some(id) = unassigned.first() {
        return Err(OmniError::InvalidConfig(format!(
            "CPU unit '{id}' has no 'socket' but other CPUs declare one; \
             set 'socket' on every CPU or on none"
        )));
    }
    let sockets: Vec<u32> = sockets.into_iter().flatten().collect();
    let socket_count = sockets
        .iter()
        .copied()
        .max()
        .map_or(0, |max| max as usize + 1);
    if socket_count > harts.len() {
        return Err(OmniError::InvalidConfig(format!(
            "CPU socket ids imply {socket_count} sockets but there are only {} CPUs",
            harts.len()
        )));
    }
    let mut seen = vec![false; socket_count];
    for socket in &sockets {
        seen[*socket as usize] = true;
    }
    if let Some(gap) = seen.iter().position(|seen| !seen) {
        return Err(OmniError::InvalidConfig(format!(
            "CPU sockets must be numbered contiguously from 0; socket {gap} has no CPU"
        )));
    }
    Ok(Some(sockets))
}

fn add_cpu_map(
    out: &mut dyn SystemDescSink,
    sockets: &[u32],
    cpu_phandles: &[PhandleRef],
) -> OmniResult<()> {
    let socket_count = sockets
        .iter()
        .copied()
        .max()
        .map_or(0, |max| max as usize + 1);
    let multi_socket = socket_count > 1;
    out.add_node("/cpus/cpu-map")?;
    for socket in 0..socket_count {
        let mut core_id = 0u32;
        let cluster_path = if multi_socket {
            let socket_path = format!("/cpus/cpu-map/socket{socket}");
            out.add_node(&socket_path)?;
            format!("{socket_path}/cluster0")
        } else {
            "/cpus/cpu-map/cluster0".to_string()
        };
        out.add_node(&cluster_path)?;
        for (cpu, socket_id) in sockets.iter().enumerate() {
            if *socket_id as usize != socket {
                continue;
            }
            let core_path = format!("{cluster_path}/core{core_id}");
            out.add_node(&core_path)?;
            out.set_property(
                &core_path,
                "cpu",
                PropValue::cell_refs(vec![CellValue::Phandle(cpu_phandles[cpu].clone())]),
            )?;
            core_id += 1;
        }
    }
    Ok(())
}
