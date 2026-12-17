//! Declarative component behavior metadata for generic simulator layers.
//!
//! Generic layers (manifest validation, boot planning) select units by
//! declared behavior instead of matching kind strings. Component classes
//! declare their behavior through
//! [`ComponentClassBuilder::behavior`](crate::class::ComponentClassBuilder::behavior);
//! [`default_behavior`] covers the built-in reference components for paths
//! where no catalog is available (documented fallback, not the primary
//! source).

use serde_json::Value;

/// Declarative behavior metadata attached to a component class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ComponentBehavior {
    /// Memory semantics: capacity is readable from the standard
    /// `size`/`size_mb` config keys via [`memory_size_from_config`].
    pub memory: Option<MemoryBehavior>,
    /// Role in the default boot assembly.
    pub boot_role: Option<BootRole>,
    /// Author sugar: synthesize a standalone TranslationDomain boundary for
    /// units of this class when the author did not declare one (IOMMU-style
    /// components).
    pub translation_domain: bool,
    /// Accelerator model family for CLI model selectors (e.g. `--kpu-model`).
    /// Generic entry code selects units by this declared family, not by kind.
    pub model_family: Option<&'static str>,
    /// Adapter-owned auxiliary unit: allowed alongside a bootable machine
    /// core without a boot role (e.g. composite child-domain bridge units).
    pub auxiliary: bool,
}

impl ComponentBehavior {
    /// No behavior declared.
    pub const fn new() -> Self {
        Self {
            memory: None,
            boot_role: None,
            translation_domain: false,
            model_family: None,
            auxiliary: false,
        }
    }

    /// Declare memory semantics.
    pub const fn with_memory(mut self, memory: MemoryBehavior) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Declare a boot role.
    pub const fn with_boot_role(mut self, role: BootRole) -> Self {
        self.boot_role = Some(role);
        self
    }

    /// Declare standalone TranslationDomain boundary synthesis.
    pub const fn with_translation_domain(mut self) -> Self {
        self.translation_domain = true;
        self
    }

    /// Declare the accelerator model family for CLI model selectors.
    pub const fn with_model_family(mut self, family: &'static str) -> Self {
        self.model_family = Some(family);
        self
    }

    /// Declare an adapter-owned auxiliary unit.
    pub const fn with_auxiliary(mut self) -> Self {
        self.auxiliary = true;
        self
    }
}

/// Marker for memory-component semantics.
///
/// The standard config contract is `size` (bytes) or `size_mb` (MiB) for the
/// capacity and `base` for the base address; see [`memory_size_from_config`]
/// and [`memory_base_from_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MemoryBehavior {}

/// Role of a component in the default boot assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootRole {
    /// Executable CPU hart unit.
    Cpu,
    /// Domain main memory (DRAM).
    Dram,
    /// Timer/interrupt provider (CLINT-style).
    Clint,
    /// External interrupt controller (PLIC-style).
    Plic,
    /// Console UART.
    Console,
}

impl BootRole {
    /// Stable role name used in diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Dram => "dram",
            Self::Clint => "clint",
            Self::Plic => "plic",
            Self::Console => "console",
        }
    }
}

/// Read a memory component's capacity from its config using the standard
/// `size` (bytes) / `size_mb` (MiB) keys.
pub fn memory_size_from_config(config: &Value) -> Option<u64> {
    config.get("size").and_then(Value::as_u64).or_else(|| {
        config
            .get("size_mb")
            .and_then(Value::as_u64)
            .map(|mb| mb.saturating_mul(1024 * 1024))
    })
}

/// Read a memory component's base address from its config.
pub fn memory_base_from_config(config: &Value, default_base: u64) -> u64 {
    config
        .get("base")
        .and_then(Value::as_u64)
        .unwrap_or(default_base)
}

/// Behavior declarations for the built-in reference components.
///
/// This table is the fallback for generic layers without a catalog
/// (catalog-less validation and reference-platform planning); component
/// classes declare the same metadata through their builders and catalogs
/// always take precedence.
pub fn default_behavior(kind: &str) -> ComponentBehavior {
    match kind {
        "rhetsim-cpu-riscv" => ComponentBehavior::new().with_boot_role(BootRole::Cpu),
        "rhetsim-mem-dram" => ComponentBehavior::new()
            .with_memory(MemoryBehavior {})
            .with_boot_role(BootRole::Dram),
        "rhetsim-mem-sram" | "rhetsim-mem-gddr" => {
            ComponentBehavior::new().with_memory(MemoryBehavior {})
        }
        "rhetsim-io-virtio-iommu-pci" => ComponentBehavior::new().with_translation_domain(),
        "rhetsim-accel-dpu-soc"
        | "rhetsim-accel-dpu-service"
        | "rhetsim-accel-dpu-doorbell"
        | "rhetsim-accel-dpu-hostwin" => ComponentBehavior::new().with_auxiliary(),
        "rhetsim-intc-clint" => ComponentBehavior::new().with_boot_role(BootRole::Clint),
        "rhetsim-intc-plic" => ComponentBehavior::new().with_boot_role(BootRole::Plic),
        "rhetsim-io-uart" => ComponentBehavior::new().with_boot_role(BootRole::Console),
        _ => ComponentBehavior::new(),
    }
}

/// Resolve a kind's boot role: catalog metadata first, reference defaults
/// second (catalog-less paths).
pub fn boot_role_of(
    catalog: Option<&crate::catalog::ComponentCatalog>,
    kind: &str,
) -> Option<BootRole> {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .and_then(|class| class.behavior.boot_role)
        .or_else(|| default_behavior(kind).boot_role)
}

/// Whether a kind's class declares standalone TranslationDomain boundary
/// synthesis (author sugar for IOMMU-style components).
pub fn translation_domain_of(
    catalog: Option<&crate::catalog::ComponentCatalog>,
    kind: &str,
) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .map(|class| class.behavior.translation_domain)
        .unwrap_or_else(|| default_behavior(kind).translation_domain)
}

/// Whether a kind's class declares an adapter-owned auxiliary unit.
pub fn auxiliary_of(catalog: Option<&crate::catalog::ComponentCatalog>, kind: &str) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .map(|class| class.behavior.auxiliary)
        .unwrap_or_else(|| default_behavior(kind).auxiliary)
}

/// Whether a kind's class declares memory behavior.
pub fn memory_behavior_of(catalog: Option<&crate::catalog::ComponentCatalog>, kind: &str) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .map(|class| class.behavior.memory.is_some())
        .unwrap_or_else(|| default_behavior(kind).memory.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn memory_size_reads_standard_keys() {
        assert_eq!(memory_size_from_config(&json!({"size": 4096})), Some(4096));
        assert_eq!(
            memory_size_from_config(&json!({"size_mb": 2})),
            Some(2 * 1024 * 1024)
        );
        assert_eq!(memory_size_from_config(&json!({"other": 1})), None);
        assert_eq!(memory_size_from_config(&json!({})), None);
    }

    #[test]
    fn base_reads_config_or_default() {
        assert_eq!(
            memory_base_from_config(&json!({"base": 0x4000_0000}), 0),
            0x4000_0000
        );
        assert_eq!(
            memory_base_from_config(&json!({}), 0x8000_0000),
            0x8000_0000
        );
    }

    #[test]
    fn default_behavior_covers_reference_components() {
        assert_eq!(
            default_behavior("rhetsim-mem-dram").boot_role,
            Some(BootRole::Dram)
        );
        assert_eq!(
            default_behavior("rhetsim-cpu-riscv").boot_role,
            Some(BootRole::Cpu)
        );
        assert!(default_behavior("rhetsim-mem-sram").memory.is_some());
        assert_eq!(default_behavior("acme-mem-psram").boot_role, None);
        assert!(default_behavior("rhetsim-io-virtio-iommu-pci").translation_domain);
        assert!(!default_behavior("rhetsim-io-uart").translation_domain);
        assert!(default_behavior("rhetsim-accel-dpu-doorbell").auxiliary);
        assert!(!default_behavior("rhetsim-accel-kpu").auxiliary);
    }

    #[test]
    fn resolution_prefers_catalog_metadata() {
        use crate::catalog::ComponentCatalog;
        use crate::class::{ComponentCategory, ComponentClass};
        let mut catalog = ComponentCatalog::default();
        let class = ComponentClass::builder("acme-mem-psram", ComponentCategory::Memory)
            .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
            .memory_factory(|_| {
                Err(rhetsim_core::error::OmniError::InvalidConfig(
                    "probe".into(),
                ))
            })
            .build()
            .expect("valid class");
        catalog.insert(class).expect("insert");
        assert!(memory_behavior_of(Some(&catalog), "acme-mem-psram"));
        assert_eq!(boot_role_of(Some(&catalog), "acme-mem-psram"), None);
        // Catalog-less resolution falls back to the reference table.
        assert_eq!(boot_role_of(None, "rhetsim-cpu-riscv"), Some(BootRole::Cpu));
        assert!(memory_behavior_of(None, "rhetsim-mem-dram"));
        // An unknown kind resolves to nothing.
        assert_eq!(boot_role_of(None, "acme-unknown"), None);
        assert!(!memory_behavior_of(None, "acme-unknown"));
    }

    #[test]
    fn behavior_serializes_as_pure_data() {
        let behavior = ComponentBehavior::new()
            .with_memory(MemoryBehavior {})
            .with_boot_role(BootRole::Dram);
        let json = serde_json::to_value(behavior).expect("serialize");
        assert_eq!(json["boot_role"], json!("dram"));
        assert_eq!(json["memory"], json!({}));
        assert_eq!(BootRole::name(BootRole::Console), "console");
    }
}
