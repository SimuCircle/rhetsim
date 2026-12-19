//! Declarative component behavior metadata for generic simulator layers.
//!
//! Generic layers (manifest validation, boot planning) select units by
//! declared behavior instead of matching kind strings. Component classes
//! declare their behavior through
//! [`ComponentClassBuilder::behavior`](crate::class::ComponentClassBuilder::behavior);
//! The component catalog is the only source of behavior metadata;
//! where no catalog is available (documented fallback, not the primary
//! source).

use serde_json::Value;

/// Asset a bootable unit requires (firmware/kernel/initrd/dtb or an extra
/// named kind).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssetRequirement {
    /// Asset kind the boot flow must provide.
    pub kind: rhetsim_core::boot::AssetKind,
    /// Whether the asset is mandatory for the unit to boot.
    pub required: bool,
}

/// Service requirement: the domain (including its shared-device group) must
/// provide at least `min` units declaring `role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ServiceRequirement {
    /// Generic service role the boot flow must find.
    pub role: crate::class::ComponentRole,
    /// Minimum number of providers.
    pub min: u32,
}

/// Boot-time requirements declared by a component class.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BootRequirements {
    /// Assets the unit consumes at boot.
    pub assets: Vec<AssetRequirement>,
    /// Generic service roles the domain must provide.
    pub services: Vec<ServiceRequirement>,
}

/// Boot-flow declaration of a component class.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BootBehavior {
    /// Asset/service requirements checked during validation and planning.
    pub requirements: BootRequirements,
}

/// Declarative behavior metadata attached to a component class.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ComponentBehavior {
    /// Memory semantics: capacity is readable from the standard
    /// `size`/`size_mb` config keys via [`memory_size_from_config`].
    pub memory: Option<MemoryBehavior>,
    /// Boot-flow requirements (assets and generic service roles).
    pub boot: Option<BootBehavior>,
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
            boot: None,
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

    /// Declare boot-flow requirements.
    pub fn with_boot(mut self, boot: BootBehavior) -> Self {
        self.boot = Some(boot);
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
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MemoryBehavior {}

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

/// Whether a kind's class declares `role`. The catalog is the only metadata
/// source: without a catalog (or without a class entry) the answer is false,
/// so catalog-less paths must build an explicit catalog.
pub fn class_has_role(
    catalog: Option<&crate::catalog::ComponentCatalog>,
    kind: &str,
    role: crate::class::ComponentRole,
) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .is_some_and(|class| class.roles.contains(&role))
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
        .unwrap_or(false)
}

/// Whether a kind's class declares an adapter-owned auxiliary unit.
pub fn auxiliary_of(catalog: Option<&crate::catalog::ComponentCatalog>, kind: &str) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .map(|class| class.behavior.auxiliary)
        .unwrap_or(false)
}

/// Whether a kind's class declares memory behavior.
pub fn memory_behavior_of(catalog: Option<&crate::catalog::ComponentCatalog>, kind: &str) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .map(|class| class.behavior.memory.is_some())
        .unwrap_or(false)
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
    fn catalog_is_the_only_role_source() {
        use crate::catalog::ComponentCatalog;
        use crate::class::{ComponentCategory, ComponentClass, ComponentRole};
        let mut catalog = ComponentCatalog::default();
        let dram = ComponentClass::builder("acme-mem-psram", ComponentCategory::Memory)
            .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
            .roles(&[ComponentRole::Memory, ComponentRole::MainMemory])
            .memory_factory(|_| {
                Err(rhetsim_core::error::OmniError::InvalidConfig(
                    "probe".into(),
                ))
            })
            .build()
            .expect("valid class");
        catalog.insert(dram).expect("insert");
        assert!(memory_behavior_of(Some(&catalog), "acme-mem-psram"));
        assert!(class_has_role(
            Some(&catalog),
            "acme-mem-psram",
            ComponentRole::MainMemory
        ));
        assert!(!class_has_role(
            Some(&catalog),
            "acme-mem-psram",
            ComponentRole::Executable
        ));
        // Without a catalog there is no fallback table: nothing resolves.
        assert!(!memory_behavior_of(None, "rhetsim-mem-dram"));
        assert!(!class_has_role(
            None,
            "rhetsim-cpu-riscv",
            ComponentRole::Executable
        ));
        assert!(!class_has_role(None, "acme-unknown", ComponentRole::Memory));
    }

    #[test]
    fn behavior_serializes_as_pure_data() {
        let boot = BootBehavior {
            requirements: BootRequirements {
                assets: vec![AssetRequirement {
                    kind: rhetsim_core::boot::AssetKind::new(
                        rhetsim_core::boot::AssetKind::FIRMWARE,
                    ),
                    required: true,
                }],
                services: vec![ServiceRequirement {
                    role: crate::class::ComponentRole::TimerSource,
                    min: 1,
                }],
            },
        };
        let behavior = ComponentBehavior::new()
            .with_memory(MemoryBehavior {})
            .with_boot(boot);
        let json = serde_json::to_value(behavior).expect("serialize");
        assert_eq!(json["memory"], json!({}));
        assert_eq!(
            json["boot"]["requirements"]["services"][0]["role"],
            json!("timer_source")
        );
        assert_eq!(
            json["boot"]["requirements"]["assets"][0]["kind"],
            json!("firmware")
        );
    }
}
