//! Typed configuration for the AArch64 CPU component.

use crate::machine::state::ArmCpu;
use rhetsim_kit::bus::mem_bus::MemBus;
use std::sync::Arc;

/// Default memory base when a CPU unit omits `mem_base`.
pub const DEFAULT_MEM_BASE: u64 = 0x8000_0000;
/// Default legacy memory size retained for manifest validation.
pub const DEFAULT_MEM_SIZE: usize = 64 * 1024;

/// Typed manifest configuration for an AArch64 CPU unit.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_config")]
pub struct ArmCpuConfig {
    /// Physical base address of the CPU's memory view.
    #[serde(default)]
    pub mem_base: Option<u64>,
    /// Legacy memory size, validated for manifest compatibility; guest memory
    /// itself comes from the domain `MemBus`.
    #[serde(default)]
    pub mem_size: Option<u64>,
    /// Reserved CPU model preset selector (ARM profiles are not registered yet).
    #[serde(default)]
    pub cpu: Option<String>,
    /// Topology socket hint.
    #[serde(default)]
    pub socket: Option<u64>,
}

fn validate_config(config: &ArmCpuConfig) -> Result<(), String> {
    let _ = config.resolved_mem_size()?;
    Ok(())
}

impl ArmCpuConfig {
    /// Parse and validate a raw manifest configuration object.
    pub fn from_json(config: &serde_json::Value) -> Result<Self, String> {
        let value = if config.is_null() {
            serde_json::json!({})
        } else {
            config.clone()
        };
        let parsed: Self = serde_json::from_value(value)
            .map_err(|error| format!("invalid ARM CPU config: {error}"))?;
        validate_config(&parsed)?;
        Ok(parsed)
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

    /// Build the concrete AArch64 CPU for class factories and boot paths.
    pub fn build(
        &self,
        id: &str,
        mem_bus: Option<Arc<MemBus>>,
        default_mem_base: u64,
    ) -> Result<ArmCpu, String> {
        let _ = self.resolved_mem_size()?;
        let mem_base = self.resolved_mem_base(default_mem_base);
        // The realizer supplies the domain memory bus; catalog/conformance
        // callers without a bus get an unmapped one.
        let bus = mem_bus.unwrap_or_else(|| Arc::new(MemBus::new("unmapped")));
        Ok(ArmCpu::with_bus(id, bus, mem_base))
    }
}
