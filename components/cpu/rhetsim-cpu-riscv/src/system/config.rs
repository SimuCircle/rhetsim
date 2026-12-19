//! Typed configuration for the RISC-V CPU component.

use crate::isa::profile::{RiscvCpuProfile, RiscvProfileTable};
use crate::{RiscvCpu, RiscvCpuType};
use rhetsim_kit::bus::mem_bus::MemBus;
use std::sync::Arc;

/// Default memory base when a CPU unit omits `mem_base`.
pub const DEFAULT_MEM_BASE: u64 = 0x8000_0000;
/// Default legacy memory size retained for manifest validation.
pub const DEFAULT_MEM_SIZE: usize = 64 * 1024;

/// Typed manifest configuration for a RISC-V CPU unit.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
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
    /// Legacy memory size, validated for manifest compatibility; guest memory
    /// itself comes from the domain `MemBus`.
    #[serde(default)]
    pub mem_size: Option<u64>,
    /// Topology socket hint consumed by the DTB builder.
    #[serde(default)]
    pub socket: Option<u64>,
}

fn validate_config(config: &RiscvCpuConfig) -> Result<(), String> {
    config.validate_with_profiles(&RiscvProfileTable::builtin())
}

impl RiscvCpuConfig {
    /// Parse and validate a raw manifest configuration object against the
    /// built-in component profile table.
    pub fn from_json(config: &serde_json::Value) -> Result<Self, String> {
        Self::from_json_with_profiles(config, &RiscvProfileTable::builtin())
    }

    /// Parse and validate a raw manifest configuration object against a
    /// component-owned profile table.
    pub fn from_json_with_profiles(
        config: &serde_json::Value,
        profiles: &RiscvProfileTable,
    ) -> Result<Self, String> {
        let value = if config.is_null() {
            serde_json::json!({})
        } else {
            config.clone()
        };
        let parsed: Self = serde_json::from_value(value)
            .map_err(|error| format!("invalid RISC-V CPU config: {error}"))?;
        parsed.validate_with_profiles(profiles)?;
        Ok(parsed)
    }

    /// Validate this configuration against a component-owned profile table.
    pub fn validate_with_profiles(&self, profiles: &RiscvProfileTable) -> Result<(), String> {
        let _ = self.resolved_profile(profiles)?;
        let _ = self.resolved_mem_size()?;
        Ok(())
    }

    /// Resolve and validate the configured CPU profile from `profiles`.
    pub fn resolved_profile<'a>(
        &self,
        profiles: &'a RiscvProfileTable,
    ) -> Result<&'a RiscvCpuProfile, String> {
        let selector = self.cpu_type.as_deref().or(self.isa.as_deref());
        let profile = profiles.resolve_optional(selector)?;
        profile.ensure_implemented()?;
        Ok(profile)
    }

    /// Resolve and validate the configured CPU profile.
    pub fn resolved_cpu_type(&self) -> Result<RiscvCpuType, String> {
        Ok(self
            .resolved_profile(&RiscvProfileTable::builtin())?
            .execution)
    }

    /// Resolved memory base, falling back to the caller-provided default.
    pub fn resolved_mem_base(&self, default: u64) -> u64 {
        self.mem_base.unwrap_or(default)
    }

    /// Resolved legacy memory size.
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
        self.build_with_profiles(id, mem_bus, default_mem_base, &RiscvProfileTable::builtin())
    }

    /// Build the concrete RISC-V CPU using a component-owned profile table.
    pub fn build_with_profiles(
        &self,
        id: &str,
        mem_bus: Option<Arc<MemBus>>,
        default_mem_base: u64,
        profiles: &RiscvProfileTable,
    ) -> Result<RiscvCpu, String> {
        let profile = self.resolved_profile(profiles)?;
        let _ = self.resolved_mem_size()?;
        let mem_base = self.resolved_mem_base(default_mem_base);
        // The realizer supplies the domain memory bus; catalog/conformance
        // callers without a bus get an unmapped one.
        let bus = mem_bus.unwrap_or_else(|| Arc::new(MemBus::new("unmapped")));
        Ok(RiscvCpu::with_bus_type(
            id,
            bus,
            mem_base,
            profile.execution,
        ))
    }
}
