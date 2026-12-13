//! CLI-independent request types.
//!
//! `ParsedArgs` stays in the entry crate; this module is the boundary between
//! parsing and manifest production.

use rhetsim_core::backend::BackendKind;
use rhetsim_manifest::FidelityRequest;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// Name of a machine provider (for example `riscv-virt` or `k230`).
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
        overrides: Overrides,
    },
    /// Load an author/expanded manifest from a file.
    Manifest {
        /// Manifest path.
        path: PathBuf,
        /// Overrides applied after loading.
        overrides: Overrides,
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
        overrides: Overrides,
    },
    /// Author/expanded manifest file.
    File(PathBuf),
}

/// Read-only inspection actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectAction {
    /// Print the manifest.
    Print,
    /// List a manifest aspect.
    List,
    /// Flatten a layered manifest.
    Flatten,
    /// Print the component/config schema.
    Schema,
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
            machine: MachineRef::new("k230"),
            overrides: Overrides::default(),
        };
        match request {
            Request::Quick { machine, .. } => assert_eq!(machine.as_str(), "k230"),
            _ => panic!("expected a quick request"),
        }
    }
}
