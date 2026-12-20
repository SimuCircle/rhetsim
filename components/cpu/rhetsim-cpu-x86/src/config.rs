//! Typed configuration for one `rhetsim-cpu-x86` machine-core unit.
//!
//! Boot assets and guest memory live in the owning domain's `[boot]`
//! description; the unit only declares CPU sizing.

/// Typed manifest configuration for `rhetsim-cpu-x86`.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_x86_cpu_config")]
pub struct X86CpuConfig {
    /// Number of vCPUs (1-64, default 1).
    #[serde(default = "default_harts")]
    pub harts: usize,
    /// Host CPU selector; only `host` is accepted.
    #[serde(default)]
    pub cpu: Option<String>,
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

/// Legacy x86 boot keys that now belong to the domain `[boot]` description.
const LEGACY_X86_BOOT_KEYS: &[&str] = &[
    "payload",
    "kernel",
    "firmware",
    "ovmf",
    "ovmf_fd",
    "initrd",
    "cmdline",
    "append",
    "mode",
    "load_addr",
    "entry",
    "stack",
    "acpi",
    "console",
    "memory_size",
    "vcpus",
    "cpu_count",
    "smp",
    "max_exits",
];

/// Legacy x86 device keys that must be declared as separate component units.
const LEGACY_X86_DEVICE_KEYS: &[&str] = &[
    "virtio_blk",
    "disk",
    "virtio_console",
    "virtio_rng",
    "virtio_net",
    "net",
    "net_backend",
    "virtio_iommu",
    "riscv_soc",
    "riscv_soc_inner_os",
    "riscv_soc_inner_uart_log",
    "riscv_soc_inner_uart_input",
    "riscv_soc_firmware",
    "riscv_soc_virtio_blk",
    "riscv_soc_virtio_inner",
    "riscv_soc_iommu",
    "riscv_soc_vdpa",
    "riscv_soc_vf_net",
    "riscv_soc_flr_boundary",
];

/// Class config validator: reject legacy keys and validate the typed config.
pub fn validate_config_value(value: &serde_json::Value) -> Result<(), String> {
    if let Some(object) = value.as_object() {
        for key in LEGACY_X86_BOOT_KEYS {
            if object.contains_key(*key) {
                return Err(format!(
                    "config.{key} is not allowed; declare x86 boot assets, memory and boot options in the domain [boot] description (config only carries harts/cpu)"
                ));
            }
        }
        for key in LEGACY_X86_DEVICE_KEYS {
            if object.contains_key(*key) {
                if key.starts_with("riscv_soc") {
                    return Err(format!(
                        "config.{key} is not allowed; declare the RISC-V endpoint as a separate rhetsim-dpu-sapphire unit"
                    ));
                }
                return Err(format!(
                    "config.{key} is not allowed; declare x86 peripherals as separate virtio-pci component units (rhetsim-io-virtio-*-pci) with explicit IRQ routes"
                ));
            }
        }
    }
    let value = if value.is_null() {
        serde_json::json!({})
    } else {
        value.clone()
    };
    let config: X86CpuConfig = serde_json::from_value(value).map_err(|error| error.to_string())?;
    validate_x86_cpu_config(&config)
}
