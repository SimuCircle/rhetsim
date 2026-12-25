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
    /// Generated system description format required by this boot core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<crate::system_desc::SystemDescriptionRequirement>,
}

/// Generic device attachment profile advertised by a component class.
///
/// CLI device flags (block/network media, PCI host) resolve the component
/// class through this metadata instead of matching concrete kind strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachRole {
    /// MMIO block device (for example virtio-mmio block).
    BlockMmio,
    /// MMIO network device (for example virtio-mmio net).
    NetMmio,
    /// PCI block function attached behind a PCI host bridge.
    BlockPci,
    /// PCI network function attached behind a PCI host bridge.
    NetPci,
    /// PCI host bridge.
    PciHost,
    /// Removable boot image slot (for example an SD card controller).
    ImageSlot,
}

impl AttachRole {
    /// Stable name used in descriptors and diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::BlockMmio => "block_mmio",
            Self::NetMmio => "net_mmio",
            Self::BlockPci => "block_pci",
            Self::NetPci => "net_pci",
            Self::PciHost => "pci_host",
            Self::ImageSlot => "image_slot",
        }
    }
}

/// Placeholder replaced with the owning unit id in companion configs.
pub const SELF_UNIT_PLACEHOLDER: &str = "$self";

/// Default companion unit materialized for a component class in author
/// manifests when the catalog is available.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanionUnit {
    /// Preferred unit id.
    pub id: String,
    /// Canonical manifest kind of the companion unit.
    pub kind: String,
    /// Config template; exact `"$self"` strings are replaced with the owning
    /// unit id.
    #[serde(default)]
    pub config: serde_json::Value,
}

/// Declarative behavior metadata attached to a component class.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ComponentBehavior {
    /// Memory semantics: capacity is readable from the standard
    /// `size`/`size_mb`/`size_kb` config keys via [`memory_size_from_config`].
    pub memory: Option<MemoryBehavior>,
    /// Boot-flow requirements (assets and generic service roles).
    pub boot: Option<BootBehavior>,
    /// System description formats contributed by this component class.
    pub system_description: Option<crate::system_desc::SystemDescriptionBehavior>,
    /// Author sugar: synthesize a standalone TranslationDomain boundary for
    /// units of this class when the author did not declare one (IOMMU-style
    /// components).
    pub translation_domain: bool,
    /// Accelerator model family for CLI model selectors (e.g. `--kpu-model`).
    /// Generic entry code selects units by this declared family, not by kind.
    pub model_family: Option<String>,
    /// Adapter-owned auxiliary unit: allowed alongside a bootable machine
    /// core without a boot role (e.g. composite child-domain bridge units).
    pub auxiliary: bool,
    /// Generic CLI attachment role advertised by this component class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<AttachRole>,
    /// Default companion units expanded with this class in author manifests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub companions: Vec<CompanionUnit>,
}

impl ComponentBehavior {
    /// No behavior declared.
    pub const fn new() -> Self {
        Self {
            memory: None,
            boot: None,
            system_description: None,
            translation_domain: false,
            model_family: None,
            auxiliary: false,
            attach: None,
            companions: Vec::new(),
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

    /// Declare system description formats contributed by this component.
    pub fn with_system_description(
        mut self,
        description: crate::system_desc::SystemDescriptionBehavior,
    ) -> Self {
        self.system_description = Some(description);
        self
    }

    /// Declare standalone TranslationDomain boundary synthesis.
    pub const fn with_translation_domain(mut self) -> Self {
        self.translation_domain = true;
        self
    }

    /// Declare the accelerator model family for CLI model selectors.
    pub fn with_model_family(mut self, family: impl Into<String>) -> Self {
        self.model_family = Some(family.into());
        self
    }

    /// Declare an adapter-owned auxiliary unit.
    pub const fn with_auxiliary(mut self) -> Self {
        self.auxiliary = true;
        self
    }

    /// Declare the generic CLI attachment role of this component class.
    pub const fn with_attach(mut self, attach: AttachRole) -> Self {
        self.attach = Some(attach);
        self
    }

    /// Declare default companion units expanded with this class.
    pub fn with_companions(mut self, companions: Vec<CompanionUnit>) -> Self {
        self.companions = companions;
        self
    }
}

/// Whether a kind's class declares the given attachment role.
pub fn class_has_attach(
    catalog: Option<&crate::catalog::ComponentCatalog>,
    kind: &str,
    role: AttachRole,
) -> bool {
    catalog
        .and_then(|catalog| catalog.get(kind))
        .is_some_and(|class| class.behavior.attach == Some(role))
}

/// Marker for memory-component semantics.
///
/// The standard config contract is `size` (bytes), `size_mb` (MiB) or
/// `size_kb` (KiB) for the capacity and `base` for the base address; see
/// [`memory_size_from_config`] and [`memory_base_from_config`].
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MemoryBehavior {}

/// Maximum guest memory capacity accepted from manifest configuration: 64 GiB.
pub const MAX_MEMORY_SIZE_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Validate a manifest or factory memory capacity against the 64 GiB bound.
pub fn validate_memory_size(size: u64) -> Result<(), String> {
    if size == 0 {
        return Err("memory size must be greater than zero".to_string());
    }
    if size > MAX_MEMORY_SIZE_BYTES {
        return Err(format!(
            "memory size {size} bytes exceeds the maximum of {MAX_MEMORY_SIZE_BYTES} bytes (64 GiB)"
        ));
    }
    Ok(())
}

/// Read a memory component's capacity from its config using the standard
/// `size` (bytes), `size_mb` (MiB) or `size_kb` (KiB) keys.
pub fn memory_size_from_config(config: &Value) -> Option<u64> {
    config
        .get("size")
        .and_then(Value::as_u64)
        .or_else(|| {
            config
                .get("size_mb")
                .and_then(Value::as_u64)
                .map(|mb| mb.saturating_mul(1024 * 1024))
        })
        .or_else(|| {
            config
                .get("size_kb")
                .and_then(Value::as_u64)
                .map(|kb| kb.saturating_mul(1024))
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
