//! Typed configuration for the AArch64 CPU component.

use crate::isa::profile::ArmCpuType;
use crate::machine::state::ArmCpu;
use rhetsim_kit::bus::mem_bus::MemBus;
use std::sync::Arc;

/// Default memory base when a CPU unit omits `mem_base`.
pub const DEFAULT_MEM_BASE: u64 = 0x8000_0000;
/// Default legacy memory size retained for manifest validation.
pub const DEFAULT_MEM_SIZE: usize = 64 * 1024;
/// Default offset from `mem_base` for per-hart spin-table mailboxes.
pub const DEFAULT_SPIN_TABLE_OFFSET: u64 = 0x1000;
/// Bytes reserved per hart in the spin-table mailbox page.
pub const SPIN_TABLE_HART_STRIDE: u64 = 8;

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
    /// CPU model / compatible selector (`cortex-a53` by default).
    #[serde(default)]
    pub cpu: Option<String>,
    /// SMP bring-up method advertised in the generated DTB.
    #[serde(default)]
    pub enable_method: Option<String>,
    /// Physical base of the per-hart spin-table mailbox page.
    #[serde(default)]
    pub spin_table_addr: Option<u64>,
    /// Topology socket hint.
    #[serde(default)]
    pub socket: Option<u64>,
}

fn validate_config(config: &ArmCpuConfig) -> Result<(), String> {
    let _ = config.resolved_mem_size()?;
    let _ = config.resolved_compatible()?;
    if let Some(method) = config.enable_method.as_deref() {
        if !matches!(method, "spin-table" | "psci") {
            return Err(format!(
                "CPU config 'enable_method' must be 'spin-table' or 'psci', got '{method}'"
            ));
        }
    }
    if let Some(addr) = config.spin_table_addr {
        if addr % 8 != 0 {
            return Err(format!(
                "CPU config 'spin_table_addr' 0x{addr:x} must be 8-byte aligned"
            ));
        }
    }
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

    /// Resolve the configured AArch64 profile.
    pub fn resolved_profile(&self) -> Result<ArmCpuType, String> {
        match self.cpu.as_deref() {
            Some(model) => ArmCpuType::parse(model),
            None => Ok(ArmCpuType::default()),
        }
    }

    /// Resolved CPU compatible string for system descriptions.
    pub fn resolved_compatible(&self) -> Result<String, String> {
        Ok(self.resolved_profile()?.compatible().to_string())
    }

    /// Resolved SMP enable-method advertised in the DTB.
    pub fn resolved_enable_method(&self) -> &str {
        self.enable_method.as_deref().unwrap_or("spin-table")
    }

    /// Resolved spin-table mailbox page base.
    pub fn resolved_spin_table_addr(&self, mem_base: u64) -> u64 {
        self.spin_table_addr
            .unwrap_or_else(|| mem_base.wrapping_add(DEFAULT_SPIN_TABLE_OFFSET))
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
        let mut cpu = ArmCpu::with_bus(id, bus, mem_base);
        cpu.set_spin_table_base(self.resolved_spin_table_addr(mem_base));
        Ok(cpu)
    }
}
