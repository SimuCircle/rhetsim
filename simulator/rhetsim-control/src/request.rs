//! CLI-independent request types.
//!
//! `ParsedArgs` stays in the entry crate; this module is the boundary between
//! parsing and manifest production.

use crate::provider::MachineRegistry;
use rhetsim_core::backend::BackendKind;
use rhetsim_core::error::OmniResult;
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
    pub fn resolve(&self, registry: &MachineRegistry) -> OmniResult<ResolvedSource> {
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
    pub fn resolve(&self, registry: &MachineRegistry) -> OmniResult<ResolvedSource> {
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
/// Machine-specific knobs (x86 flat-payload mode, inner-SoC options, ...) live
/// in [`Overrides::machine`] until their typed providers land in 5A.2.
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
    /// Machine-specific overrides for the provider to interpret.
    pub machine: BTreeMap<String, serde_json::Value>,
    /// x86 KVM quick-mode options.
    pub x86: Option<X86Overrides>,
}

/// x86 KVM quick-mode options.
#[derive(Clone, Debug, Default)]
pub struct X86Overrides {
    /// Flat payload or bzImage.
    pub payload: Option<PathBuf>,
    /// Firmware image (OVMF).
    pub firmware: Option<PathBuf>,
    /// Flat-payload mode (`real16`, `protected32`, `long64`).
    pub mode: Option<String>,
    /// Payload load address.
    pub load_addr: Option<u64>,
    /// Entry address.
    pub entry: Option<u64>,
    /// Stack address.
    pub stack: Option<u64>,
    /// vCPU count.
    pub vcpus: Option<usize>,
    /// Guest memory size in bytes.
    pub memory_size: Option<u64>,
    /// Kernel command line / bzImage cmdline.
    pub cmdline: Option<String>,
    /// bzImage initrd.
    pub initrd: Option<PathBuf>,
    /// PCI virtio-blk images.
    pub virtio_blk: Vec<PathBuf>,
    /// Attach virtio-console.
    pub virtio_console: bool,
    /// Attach virtio-rng.
    pub virtio_rng: bool,
    /// Attach virtio-net.
    pub virtio_net: bool,
    /// Network backend (`user`/`slirp`/`tap`/...).
    pub net_backend: Option<String>,
    /// Mirror COM1 to stdout.
    pub console: Option<bool>,
    /// Build ACPI tables for bzImage boots.
    pub acpi: Option<bool>,
    /// Attach a virtio-iommu.
    pub virtio_iommu: bool,
    /// Enable the inner RISC-V SoC endpoint.
    pub riscv_soc: bool,
    /// Inner SoC OpenSBI/Linux bundle directory.
    pub riscv_soc_inner_os: Option<PathBuf>,
    /// Inner SoC UART log.
    pub riscv_soc_inner_uart_log: Option<PathBuf>,
    /// Inner SoC UART input FIFO.
    pub riscv_soc_inner_uart_input: Option<PathBuf>,
    /// Inner SoC bare-metal firmware.
    pub riscv_soc_firmware: Option<PathBuf>,
    /// Inner SoC virtio-blk function.
    pub riscv_soc_virtio_blk: bool,
    /// Inner SoC virtio-blk through the inner OS.
    pub riscv_soc_virtio_inner: bool,
    /// Inner SoC IOMMU.
    pub riscv_soc_iommu: bool,
    /// Inner SoC vDPA.
    pub riscv_soc_vdpa: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_ref_round_trips() {
        let machine = MachineRef::from("riscv-virt");
        assert_eq!(machine.as_str(), "riscv-virt");
        assert_eq!(machine.to_string(), "riscv-virt");
    }

    #[test]
    fn overrides_default_is_empty() {
        let overrides = Overrides::default();
        assert!(overrides.machine.is_empty());
        assert!(overrides.virtio_blk.is_empty());
        assert!(overrides.backend.is_none());
    }

    #[test]
    fn request_carries_provider_and_overrides() {
        let request = Request::Quick {
            machine: MachineRef::new("canmv-k230"),
            overrides: Box::default(),
        };
        match request {
            Request::Quick { machine, .. } => assert_eq!(machine.as_str(), "canmv-k230"),
            _ => panic!("expected a quick request"),
        }
    }
    #[test]
    fn quick_source_resolves_through_provider() {
        let registry = crate::providers::default_registry();
        let source = ManifestSource::Quick {
            machine: MachineRef::new("virt"),
            overrides: Box::default(),
        };
        let resolved = source.resolve(&registry).unwrap();
        assert_eq!(resolved.document.name(), "riscv-virt");
        assert!(resolved.document.as_author().is_some());
        assert_eq!(resolved.manifest_dir, PathBuf::from("."));
    }

    #[test]
    fn file_source_resolves_document_and_asset_dir() {
        let registry = crate::providers::default_registry();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../platforms/reference/embedded/riscv-virt/machine.toml");
        let resolved = ManifestSource::File(path.clone())
            .resolve(&registry)
            .unwrap();
        assert_eq!(resolved.document.name(), "riscv-virt");
        assert_eq!(resolved.manifest_dir, path.parent().unwrap());
    }
}
