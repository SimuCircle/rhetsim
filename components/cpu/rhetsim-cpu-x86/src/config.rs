//! Typed configuration for one `rhetsim-cpu-x86` machine-core unit.
//!
//! Boot assets and guest memory live in the owning domain's `[boot]`
//! description. Inline endpoint fields are kept temporarily until the
//! heterogeneous RISC-V PCIe endpoint moves to its own component unit.

/// Typed manifest configuration for `rhetsim-cpu-x86`.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_component::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_x86_cpu_config")]
pub struct X86CpuConfig {
    /// Number of vCPUs (1-64, default 1).
    #[serde(default = "default_harts")]
    pub harts: usize,
    /// Host CPU selector; only `host` is accepted.
    #[serde(default)]
    pub cpu: Option<String>,
    /// Temporary endpoint attachment: inner RISC-V SoC/DPU.
    #[serde(default)]
    pub riscv_soc: Option<bool>,
    #[serde(default)]
    pub riscv_soc_inner_os: Option<String>,
    #[serde(default)]
    pub riscv_soc_inner_uart_log: Option<String>,
    #[serde(default)]
    pub riscv_soc_inner_uart_input: Option<String>,
    #[serde(default)]
    pub riscv_soc_firmware: Option<String>,
    #[serde(default)]
    pub riscv_soc_virtio_blk: Option<bool>,
    #[serde(default)]
    pub riscv_soc_virtio_inner: Option<bool>,
    #[serde(default)]
    pub riscv_soc_iommu: Option<bool>,
    #[serde(default)]
    pub riscv_soc_vdpa: Option<bool>,
    #[serde(default)]
    pub riscv_soc_vf_net: Option<String>,
    #[serde(default)]
    pub riscv_soc_flr_boundary: Option<String>,
}

fn default_harts() -> usize {
    1
}

fn validate_x86_cpu_config(config: &X86CpuConfig) -> Result<(), String> {
    if !(1..=64).contains(&config.harts) {
        return Err(format!(
            "harts must be between 1 and 64, got {}",
            config.harts
        ));
    }
    if let Some(cpu) = &config.cpu {
        if cpu != "host" {
            return Err(format!("cpu must be \"host\" or omitted, got '{cpu}'"));
        }
    }
    Ok(())
}
