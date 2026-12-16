//! Typed configuration for the RISC-V CPU component.

use crate::{RiscvCpu, RiscvCpuType};
use rhetsim_component::rhetsim_core::bus::mem_bus::MemBus;
use std::sync::Arc;

/// Default memory base when a CPU unit omits `mem_base`.
pub const DEFAULT_MEM_BASE: u64 = 0x8000_0000;
/// Default flat memory size used when no memory bus is attached.
pub const DEFAULT_MEM_SIZE: usize = 64 * 1024;

/// Typed manifest configuration for a RISC-V CPU unit.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_component::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_config")]
pub struct RiscvCpuConfig {
    /// CPU profile selector (for example `thead-c908-full`).
    #[serde(default)]
    pub cpu_type: Option<String>,
    /// Legacy alias for `cpu_type`.
    #[serde(default)]
    pub isa: Option<String>,
    /// Physical base address of the CPU's memory view.
    #[serde(default)]
    pub mem_base: Option<u64>,
    /// Flat memory size when no memory bus is attached.
    #[serde(default)]
    pub mem_size: Option<u64>,
    /// Topology socket hint consumed by the DTB builder.
    #[serde(default)]
    pub socket: Option<u64>,
}

fn validate_config(config: &RiscvCpuConfig) -> Result<(), String> {
    let _ = config.resolved_cpu_type()?;
    let _ = config.resolved_mem_size()?;
    Ok(())
}

impl RiscvCpuConfig {
    /// Parse and validate a raw manifest configuration object.
    pub fn from_json(config: &serde_json::Value) -> Result<Self, String> {
        let value = if config.is_null() {
            serde_json::json!({})
        } else {
            config.clone()
        };
        let parsed: Self = serde_json::from_value(value)
            .map_err(|error| format!("invalid RISC-V CPU config: {error}"))?;
        validate_config(&parsed)?;
        Ok(parsed)
    }

    /// Resolve and validate the configured CPU profile.
    pub fn resolved_cpu_type(&self) -> Result<RiscvCpuType, String> {
        let name = self
            .cpu_type
            .as_deref()
            .or(self.isa.as_deref())
            .unwrap_or_else(|| RiscvCpuType::default().name());
        let cpu_type = RiscvCpuType::parse(name)?;
        cpu_type.ensure_implemented()?;
        Ok(cpu_type)
    }

    /// Resolved memory base, falling back to the caller-provided default.
    pub fn resolved_mem_base(&self, default: u64) -> u64 {
        self.mem_base.unwrap_or(default)
    }

    /// Resolved flat memory size.
    pub fn resolved_mem_size(&self) -> Result<usize, String> {
        let size = self.mem_size.unwrap_or(DEFAULT_MEM_SIZE as u64);
        let size = usize::try_from(size)
            .map_err(|_| format!("CPU config 'mem_size' {size} does not fit usize"))?;
        if size == 0 {
            return Err("CPU config 'mem_size' must be greater than zero".to_string());
        }
        Ok(size)
    }

    /// Build the concrete RISC-V CPU for boot, child or class factories.
    pub fn build(
        &self,
        id: &str,
        mem_bus: Option<Arc<MemBus>>,
        default_mem_base: u64,
    ) -> Result<RiscvCpu, String> {
        let cpu_type = self.resolved_cpu_type()?;
        let mem_base = self.resolved_mem_base(default_mem_base);
        Ok(match mem_bus {
            Some(bus) => RiscvCpu::with_bus_type(id, bus, mem_base, cpu_type),
            None => RiscvCpu::new_with_type(id, self.resolved_mem_size()?, mem_base, cpu_type),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_component::rhetsim_core::unit::Unit;

    #[test]
    fn reset_restores_boot_state_without_touching_other_instances() {
        let mut first = RiscvCpuConfig::default()
            .build("cpu0", None, DEFAULT_MEM_BASE)
            .expect("first CPU");
        let mut second = RiscvCpuConfig::default()
            .build("cpu1", None, DEFAULT_MEM_BASE)
            .expect("second CPU");
        first.set_reg(1, 0x55);
        first.set_pc(0x8020_0000);
        second.set_reg(1, 0xAA);
        second.set_pc(0x8040_0000);

        first.reset().expect("reset first CPU");
        assert_eq!(first.reg(1), 0);
        assert_eq!(first.pc(), DEFAULT_MEM_BASE);
        assert_eq!(second.reg(1), 0xAA);
        assert_eq!(second.pc(), 0x8040_0000);
    }
}
