//! Public IP package manifest, evidence, audit, and error types.

use super::manifest::{host_platform, parse_abi};
use serde::{Deserialize, Serialize};

/// Current `ip.toml` schema version.
pub const IP_MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Current install metadata schema version.
pub const IP_INSTALL_SCHEMA_VERSION: u32 = 1;
/// Environment variable overriding the local IP library root.
pub const IP_LIBRARY_ENV: &str = "RHETSIM_IP_DIR";

/// IP package/library/conformance error.
#[derive(Debug, thiserror::Error)]
pub enum IpError {
    /// Invalid `ip.toml` or package metadata.
    #[error("IP manifest: {0}")]
    Manifest(String),
    /// Invalid package contents or layout.
    #[error("IP package: {0}")]
    Package(String),
    /// Local library operation failed.
    #[error("IP library: {0}")]
    Library(String),
    /// Dynamic plugin loader failure.
    #[error(transparent)]
    Plugin(#[from] rhetsim_plugin_host::PluginError),
    /// Filesystem failure.
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    /// JSON failure.
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// TOML failure.
    #[error("TOML: {0}")]
    Toml(#[from] toml::de::Error),
}

/// One class declared by an IP package.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpClassSpec {
    /// Component kind exported by the dynamic plugin.
    pub kind: String,
    /// Optional relative path to a representative conformance config JSON.
    #[serde(default)]
    pub config: Option<String>,
}

/// One library entry for a host platform.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpLibrarySpec {
    /// Host platform string (`<os>-<arch>`, e.g. `linux-x86_64`).
    pub platform: String,
    /// Relative path to the dynamic library inside the package.
    pub path: String,
}

/// Parsed `ip.toml` manifest.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpManifest {
    /// Manifest schema version (must be 1).
    pub schema_version: u32,
    /// Package name (also the plugin name).
    pub name: String,
    /// Package version (also the plugin version).
    pub version: String,
    /// Plugin ABI version as `major.minor`.
    pub abi: String,
    /// License identifier/notice.
    pub license: String,
    /// Package source label recorded in evidence (default `local`).
    #[serde(default)]
    pub source: Option<String>,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// Declared classes.
    #[serde(rename = "class", default)]
    pub classes: Vec<IpClassSpec>,
    /// Declared per-platform libraries.
    #[serde(rename = "library", default)]
    pub libraries: Vec<IpLibrarySpec>,
}

impl IpManifest {
    /// Parsed ABI major/minor.
    pub fn abi_version(&self) -> Result<(u32, u32), IpError> {
        parse_abi(&self.abi)
    }

    /// Source label recorded in evidence.
    pub fn source_label(&self) -> &str {
        self.source.as_deref().unwrap_or("local")
    }

    /// Select the library matching the current host platform.
    pub fn host_library(&self) -> Result<&IpLibrarySpec, IpError> {
        let host = host_platform();
        self.libraries
            .iter()
            .find(|library| library.platform == host)
            .ok_or_else(|| {
                let available: Vec<&str> = self
                    .libraries
                    .iter()
                    .map(|library| library.platform.as_str())
                    .collect();
                IpError::Package(format!(
                    "no library for host platform '{host}' (available: {})",
                    available.join(", ")
                ))
            })
    }
}

/// Generated conformance record for one class.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpClassRecord {
    /// Class kind.
    pub kind: String,
    /// Relative path of the generated conformance JSON report.
    pub conformance_json: String,
    /// SHA-256 digest of the report JSON file.
    pub conformance_json_digest: String,
    /// Relative path of the generated conformance Markdown report.
    pub conformance_markdown: String,
    /// SHA-256 digest of the report Markdown file.
    pub conformance_markdown_digest: String,
}

/// Persisted install metadata written as `install.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstalledRecord {
    /// Metadata schema version.
    pub schema_version: u32,
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Canonical package content digest (`sha256:<hex>`).
    pub digest: String,
    /// Plugin ABI declaration (`major.minor`).
    pub abi: String,
    /// License.
    pub license: String,
    /// Source label.
    pub source: String,
    /// Host platform of the selected library.
    pub platform: String,
    /// Relative path of the selected library.
    pub library: String,
    /// Original install input path (not part of the package digest).
    pub origin: String,
    /// Install timestamp in Unix nanoseconds (not canonical evidence).
    pub installed_at_unix_ns: u64,
    /// Conformance records per declared class.
    pub classes: Vec<IpClassRecord>,
}

/// Conformance summary for one class in evidence.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpClassEvidence {
    /// Class kind.
    pub kind: String,
    /// SHA-256 digest of the stored conformance JSON report.
    pub conformance_digest: String,
    /// Whether the conformance suite passed.
    pub conformance_passed: bool,
}

/// Canonical evidence record for one IP package.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpEvidence {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Package content digest.
    pub digest: String,
    /// Plugin ABI declaration.
    pub abi: String,
    /// License.
    pub license: String,
    /// Source label.
    pub source: String,
    /// Host platform.
    pub platform: String,
    /// Classes with conformance report digests.
    pub classes: Vec<IpClassEvidence>,
}

impl IpEvidence {
    pub(super) fn from_record(record: &InstalledRecord) -> Self {
        Self {
            name: record.name.clone(),
            version: record.version.clone(),
            digest: record.digest.clone(),
            abi: record.abi.clone(),
            license: record.license.clone(),
            source: record.source.clone(),
            platform: record.platform.clone(),
            classes: record
                .classes
                .iter()
                .map(|class| IpClassEvidence {
                    kind: class.kind.clone(),
                    conformance_digest: class.conformance_json_digest.clone(),
                    conformance_passed: true,
                })
                .collect(),
        }
    }

    /// Stable event detail string used in canonical timeline events.
    pub fn event_detail(&self) -> String {
        let classes: Vec<&str> = self
            .classes
            .iter()
            .map(|class| class.kind.as_str())
            .collect();
        format!(
            "name={} version={} digest={} classes={}",
            self.name,
            self.version,
            self.digest,
            classes.join(",")
        )
    }
}

/// Audit record persisted in `<library>/audit.jsonl`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpAuditRecord {
    /// `install` or `remove`.
    pub action: String,
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Package content digest.
    pub digest: String,
    /// Source label.
    pub source: String,
    /// License.
    pub license: String,
    /// Timestamp in Unix nanoseconds (library audit only).
    pub at_unix_ns: u64,
}

/// Canonical session evidence audit entry (no host timestamps).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpAuditEvidence {
    /// `install` or `remove`.
    pub action: String,
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Package content digest.
    pub digest: String,
    /// Source label.
    pub source: String,
    /// License.
    pub license: String,
}

impl From<&IpAuditRecord> for IpAuditEvidence {
    fn from(record: &IpAuditRecord) -> Self {
        Self {
            action: record.action.clone(),
            name: record.name.clone(),
            version: record.version.clone(),
            digest: record.digest.clone(),
            source: record.source.clone(),
            license: record.license.clone(),
        }
    }
}
