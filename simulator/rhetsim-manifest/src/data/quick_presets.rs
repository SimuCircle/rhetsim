//! Declarative quick-mode role identifiers and device templates.

use rhetsim_core::error::{RhetError, RhetResult};
use serde::Deserialize;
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

/// Declarative quick-mode data table.
#[derive(Debug, Deserialize)]
pub struct QuickPresets {
    pub roles: QuickRoleKinds,
    pub flat_boot: QuickFlatBoot,
    pub x86_device: Vec<QuickDeviceTemplate>,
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
