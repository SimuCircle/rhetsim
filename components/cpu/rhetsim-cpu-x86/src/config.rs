//! Typed configuration for one `rhetsim-cpu-x86` machine-core unit.
//!
//! Boot assets and guest memory live in the owning domain's `[boot]`
//! description. Device attachment and inline endpoint fields are kept
//! temporarily until the x86 peripherals move to independent component units.

use serde_json::Value;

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
    /// Temporary device attachment: virtio-blk disk image(s).
    #[serde(default)]
    pub virtio_blk: Option<Value>,
    /// Legacy alias of `virtio_blk`.
    #[serde(default)]
    pub disk: Option<Value>,
    /// Temporary device attachment: virtio-console device.
    #[serde(default)]
    pub virtio_console: Option<bool>,
    /// Temporary device attachment: virtio-rng device.
    #[serde(default)]
    pub virtio_rng: Option<bool>,
    /// Temporary device attachment: virtio-net NIC (bool or backend string).
    #[serde(default)]
    pub virtio_net: Option<Value>,
    /// Legacy alias of `virtio_net`.
    #[serde(default)]
    pub net: Option<Value>,
    /// virtio-net backend name.
    #[serde(default)]
    pub net_backend: Option<String>,
    /// Temporary device attachment: virtio-iommu.
    #[serde(default)]
    pub virtio_iommu: Option<bool>,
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

fn validate_string_or_list(field: &str, value: &Value) -> Result<(), String> {
    match value {
        Value::String(_) => Ok(()),
        Value::Array(items) if items.iter().all(Value::is_string) => Ok(()),
        _ => Err(format!(
            "config.{field} must be a string or an array of strings"
        )),
    }
}

fn validate_bool_or_string(field: &str, value: &Value) -> Result<(), String> {
    match value {
        Value::Bool(_) | Value::String(_) => Ok(()),
        _ => Err(format!(
            "config.{field} must be a boolean or a backend string"
        )),
    }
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
    for (field, value) in [("virtio_blk", &config.virtio_blk), ("disk", &config.disk)] {
        if let Some(value) = value {
            validate_string_or_list(field, value)?;
        }
    }
    for (field, value) in [("virtio_net", &config.virtio_net), ("net", &config.net)] {
        if let Some(value) = value {
            validate_bool_or_string(field, value)?;
        }
    }
    if config.net_backend.is_some() && config.virtio_net.is_none() && config.net.is_none() {
        return Err("config.net_backend requires config.virtio_net".to_string());
    }
    Ok(())
}
