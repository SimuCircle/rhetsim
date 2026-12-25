//! CLI-independent request types.
//!
//! `ParsedArgs` stays in the entry crate; this module is the boundary between
//! parsing and manifest production.

use crate::machine_provider::MachineRegistry;
use rhetsim_core::backend::BackendKind;
use rhetsim_core::error::RhetResult;
pub use rhetsim_manifest::x86_quick::X86Overrides;
use rhetsim_manifest::{FidelityRequest, ManifestDocument};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Name of a machine provider (for example `riscv-virt` or `canmv-k230`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MachineRef(String);

impl MachineRef {
    /// Create a machine reference from a provider name.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Provider name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MachineRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<&str> for MachineRef {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for MachineRef {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// A control request, independent of CLI syntax.
#[derive(Clone, Debug)]
pub enum Request {
    /// Select a machine provider and apply quick-mode overrides.
    Quick {
        /// Machine provider to select.
        machine: MachineRef,
        /// Overrides on the provider defaults.
        overrides: Box<Overrides>,
    },
    /// Load an author/expanded manifest from a file.
    Manifest {
        /// Manifest path.
        path: PathBuf,
        /// Overrides applied after loading.
        overrides: Box<Overrides>,
    },
    /// Load a scenario file (manifest plus optional scenario metadata).
    Scenario {
        /// Scenario path.
        path: PathBuf,
        /// Overrides applied after loading.
        overrides: Box<Overrides>,
    },
    /// Read-only inspection of a manifest source.
    Inspect {
        /// Source to inspect.
        source: ManifestSource,
        /// Inspection action.
        action: InspectAction,
    },
}

/// Where an inspect request gets its manifest from.
#[derive(Clone, Debug)]
pub enum ManifestSource {
    /// Quick-mode source: a machine plus overrides.
    Quick {
        /// Machine provider to select.
        machine: MachineRef,
        /// Overrides on the provider defaults.
        overrides: Box<Overrides>,
    },
    /// Author/expanded manifest file.
    File(PathBuf),
    /// Scenario file: a manifest with optional scenario metadata.
    Scenario(PathBuf),
}

/// Read-only inspection actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectAction {
    /// Print the authored flat manifest TOML.
    PrintManifest,
    /// Print the canonical expanded manifest TOML.
    PrintExpanded,
    /// Print the generated DTB as DTS.
    PrintDtb,
    /// Print the boot asset plan.
    PrintBootPlan,
    /// List the expanded domain tree.
    ListDomains,
    /// List execution scopes.
    ListScopes,
    /// List boundaries.
    ListBoundaries,
    /// List power metadata and grants.
    ListPower,
    /// Flatten a layered manifest and print it, or write it to `out`.
    Flatten {
        /// Optional output path instead of stdout.
        out: Option<PathBuf>,
    },
    /// Print the component/config schema.
    Schema,
}

/// A manifest source resolved to a document plus its asset directory.
#[derive(Clone, Debug)]
pub struct ResolvedSource {
    /// Loaded author or expanded document.
    pub document: ManifestDocument,
    /// Directory used to resolve relative assets.
    pub manifest_dir: PathBuf,
    /// Scenario metadata, when resolved from a scenario source.
    pub scenario: Option<crate::scenario::ScenarioMeta>,
    /// Prebuilt DTB bytes carried by a quick machine preset.
    pub boot_dtb: Option<&'static [u8]>,
}

impl ManifestSource {
    /// Resolve a quick provider or a manifest file into a document.
    pub fn resolve(&self, registry: &MachineRegistry) -> RhetResult<ResolvedSource> {
        match self {
            ManifestSource::Quick { machine, overrides } => {
                let provider = registry.resolve(machine)?;
                let manifest = provider.build(overrides)?;
                Ok(ResolvedSource {
                    document: ManifestDocument::Author(manifest),
                    manifest_dir: PathBuf::from("."),
                    scenario: None,
                    boot_dtb: provider.boot_dtb(),
                })
            }
            ManifestSource::File(path) => {
                let loaded = rhetsim_manifest::loader::load_document_from_file(path)?;
                let manifest_dir = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                Ok(ResolvedSource {
                    document: loaded.document,
                    manifest_dir,
                    scenario: None,
                    boot_dtb: None,
                })
            }
            ManifestSource::Scenario(path) => crate::scenario::ScenarioProvider::load(path),
        }
    }
}

impl Request {
    /// Resolve the manifest document behind this request.
    pub fn resolve(&self, registry: &MachineRegistry) -> RhetResult<ResolvedSource> {
        match self {
            Request::Quick { machine, overrides } => ManifestSource::Quick {
                machine: machine.clone(),
                overrides: overrides.clone(),
            }
            .resolve(registry),
            Request::Manifest { path, .. } => ManifestSource::File(path.clone()).resolve(registry),
            Request::Scenario { path, .. } => {
                ManifestSource::Scenario(path.clone()).resolve(registry)
            }
            Request::Inspect { source, .. } => source.resolve(registry),
        }
    }
}

/// Quick-mode overrides applied to a machine provider's defaults.
///
/// Machine-specific typed configuration travels in [`Overrides::machine`],
/// keyed by the provider's configuration namespace (for example `"x86"`).
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// CPU profile override.
    pub cpu: Option<String>,
    /// Guest memory size in bytes.
    pub memory: Option<u64>,
    /// Hart count.
    pub smp: Option<usize>,
    /// Optional socket count.
    pub sockets: Option<usize>,
    /// Firmware image.
    pub firmware: Option<PathBuf>,
    /// Kernel image.
    pub kernel: Option<PathBuf>,
    /// Initrd image.
    pub initrd: Option<PathBuf>,
    /// External DTB.
    pub dtb: Option<PathBuf>,
    /// Kernel command line.
    pub append: Option<String>,
    /// Virtio-mmio block images.
    pub virtio_blk: Vec<PathBuf>,
    /// Requested execution backend.
    pub backend: Option<BackendKind>,
    /// Requested model fidelity.
    pub fidelity: Option<FidelityRequest>,
    /// Machine-specific typed overrides for the provider to interpret.
    pub machine: BTreeMap<String, serde_json::Value>,
}

impl Overrides {
    /// Attach provider-owned typed configuration under `key`.
    pub fn with_machine_config<T: serde::Serialize>(
        mut self,
        key: &str,
        config: &T,
    ) -> Result<Self, serde_json::Error> {
        self.machine
            .insert(key.to_string(), serde_json::to_value(config)?);
        Ok(self)
    }
}
