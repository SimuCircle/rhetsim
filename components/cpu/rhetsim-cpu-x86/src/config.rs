//! Typed configuration for one `rhetsim-cpu-x86` machine-core unit.
//!
//! Boot assets and guest memory live in the owning domain's `[boot]`
//! description; the unit only declares CPU sizing.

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
