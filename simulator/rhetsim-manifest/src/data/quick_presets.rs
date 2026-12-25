//! Declarative quick-mode role identifiers and device templates.

use rhetsim_core::error::{RhetError, RhetResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Unit kinds used by quick-mode overrides, resolved from data at runtime.
#[derive(Debug, Deserialize)]
pub struct QuickRoleKinds {
    pub riscv_cpu: String,
    pub riscv_dram: String,
    pub riscv_intc: String,
    pub riscv_virtio_blk_mmio: String,
    pub x86_cpu: String,
    pub x86_service: String,
}

/// Defaults for x86 flat-payload quick boots.
#[derive(Debug, Deserialize)]
pub struct QuickFlatBoot {
    pub mode: String,
    pub load_addr: u64,
    pub entry: Option<u64>,
    pub stack: u64,
}

/// One declarative quick-mode device template.
#[derive(Debug, Deserialize)]
pub struct QuickDeviceTemplate {
    pub key: String,
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub pci: bool,
    #[serde(default)]
    pub iommu: bool,
    #[serde(default)]
    pub repeatable: bool,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
}

/// Declarative boot-payload signature used by quick-mode classification.
#[derive(Debug, Deserialize)]
pub struct QuickBootPayload {
    pub flag_offset: usize,
    pub flag: u16,
    pub magic_offset: usize,
    pub magic: u32,
}

impl QuickBootPayload {
    /// Whether `data` carries this little-endian boot-payload signature.
    pub fn matches(&self, data: &[u8]) -> bool {
        let flag_end = self.flag_offset + 2;
        let magic_end = self.magic_offset + 4;
        if data.len() < flag_end || data.len() < magic_end {
            return false;
        }
        let flag = u16::from_le_bytes([data[self.flag_offset], data[self.flag_offset + 1]]);
        let magic = u32::from_le_bytes([
            data[self.magic_offset],
            data[self.magic_offset + 1],
            data[self.magic_offset + 2],
            data[self.magic_offset + 3],
        ]);
        flag == self.flag && magic == self.magic
    }
}

/// One canonical CPU profile and its accepted selector aliases.
#[derive(Debug, Serialize, Deserialize)]
pub struct QuickCpuProfile {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Default RISC-V quick-mode boot arguments.
#[derive(Debug, Default, Deserialize)]
pub struct QuickRiscvBoot {
    #[serde(default)]
    pub append: String,
}

/// Declarative quick-mode data table.
#[derive(Debug, Deserialize)]
pub struct QuickPresets {
    pub roles: QuickRoleKinds,
    pub flat_boot: QuickFlatBoot,
    pub x86_device: Vec<QuickDeviceTemplate>,
    #[serde(default)]
    pub boot_payload: Option<QuickBootPayload>,
    #[serde(default)]
    pub cpu_profiles: Vec<QuickCpuProfile>,
    #[serde(default)]
    pub riscv_boot: QuickRiscvBoot,
}

impl QuickPresets {
    /// Look up a quick device template by its semantic key.
    pub fn device(&self, key: &str) -> Option<&QuickDeviceTemplate> {
        self.x86_device.iter().find(|device| device.key == key)
    }

    /// Look up a required quick device template.
    ///
    /// Embedded preset data missing a required template is a structured
    /// configuration error, never a panic on the production path.
    pub fn require_device(&self, key: &str) -> RhetResult<&QuickDeviceTemplate> {
        self.device(key).ok_or_else(|| {
            RhetError::InvalidConfig(format!("missing quick device template '{key}'"))
        })
    }

    /// Normalize a requested RISC-V CPU profile alias from declarative data.
    pub fn normalize_cpu_profile(&self, requested: &str) -> Result<String, String> {
        for profile in &self.cpu_profiles {
            if profile.name == requested || profile.aliases.iter().any(|alias| alias == requested) {
                return Ok(profile.name.clone());
            }
        }
        let known = self
            .cpu_profiles
            .iter()
            .map(|profile| profile.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!(
            "unknown CPU profile '{requested}': unknown RISC-V CPU type '{requested}' (known: {known})"
        ))
    }

    /// Default RISC-V quick-mode kernel command line.
    pub fn riscv_default_append(&self) -> &str {
        &self.riscv_boot.append
    }
}

impl QuickDeviceTemplate {
    /// Build the unit config from template defaults plus host/binding/extra fields.
    pub fn config_with(
        &self,
        host: &str,
        iommu: Option<&str>,
        extra: &[(&str, serde_json::Value)],
    ) -> serde_json::Value {
        let mut object = serde_json::Map::new();
        object.insert("host".to_string(), serde_json::json!(host));
        if let Some(iommu) = iommu {
            object.insert("iommu".to_string(), serde_json::json!(iommu));
        }
        for (key, value) in &self.config {
            object.insert(key.clone(), serde_json::json!(value));
        }
        for (key, value) in extra {
            object.insert((*key).to_string(), value.clone());
        }
        serde_json::Value::Object(object)
    }
}

static QUICK_PRESETS: OnceLock<QuickPresets> = OnceLock::new();

/// Embedded quick-mode preset data.
pub fn quick_presets() -> &'static QuickPresets {
    QUICK_PRESETS.get_or_init(|| {
        toml::from_str(include_str!("quick_presets.toml")).expect("embedded quick preset data")
    })
}

/// Look up one declarative quick device template by semantic key.
pub fn quick_device(key: &str) -> Option<&'static QuickDeviceTemplate> {
    quick_presets().device(key)
}
