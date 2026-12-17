//! Local IP packages (`ip.toml`), library store, conformance gate and
//! session-scoped load/unload state.
//!
//! An IP package is a directory with an `ip.toml` manifest, one or more
//! per-platform dynamic plugin libraries, optional config/schema/docs and a
//! `conformance/` area. `install` validates the package, loads its dynamic
//! library, runs the Component Kit conformance harness for every declared
//! class and only then commits the package into the local library with
//! digest/conformance metadata. `load` verifies the installed package digest
//! and conformance report digests before registering its classes.

mod library;
mod session;

pub use library::{InstalledOutcome, IpLibrary, LoadedIp};
pub use session::IpSession;

use rhetsim_component_conformance::Conformance;
use rhetsim_core::digest::sha256_prefixed;
use rhetsim_kit::ComponentClass;
use rhetsim_plugin_host::{load_plugin, LoadedPlugin};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
pub struct IpClassSpec {
    /// Component kind exported by the dynamic plugin.
    pub kind: String,
    /// Optional relative path to a representative conformance config JSON.
    #[serde(default)]
    pub config: Option<String>,
}

/// One library entry for a host platform.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IpLibrarySpec {
    /// Host platform string (`<os>-<arch>`, e.g. `linux-x86_64`).
    pub platform: String,
    /// Relative path to the dynamic library inside the package.
    pub path: String,
}

/// Parsed `ip.toml` manifest.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
    fn from_record(record: &InstalledRecord) -> Self {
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

/// Host platform identifier used in `ip.toml` (`<os>-<arch>`).
pub fn host_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Parse an `ip.toml` from `root/ip.toml`.
pub fn load_manifest(root: &Path) -> Result<IpManifest, IpError> {
    let path = root.join("ip.toml");
    let text = fs::read_to_string(&path)
        .map_err(|error| IpError::Manifest(format!("read '{}': {error}", path.display())))?;
    let manifest: IpManifest = toml::from_str(&text)
        .map_err(|error| IpError::Manifest(format!("parse '{}': {error}", path.display())))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Validate manifest fields and relative paths.
pub fn validate_manifest(manifest: &IpManifest) -> Result<(), IpError> {
    if manifest.schema_version != IP_MANIFEST_SCHEMA_VERSION {
        return Err(IpError::Manifest(format!(
            "unsupported schema_version {} (expected {IP_MANIFEST_SCHEMA_VERSION})",
            manifest.schema_version
        )));
    }
    validate_id(&manifest.name, "package name")?;
    validate_id(&manifest.version, "package version")?;
    parse_abi(&manifest.abi)?;
    if manifest.license.trim().is_empty() {
        return Err(IpError::Manifest("license must not be empty".to_string()));
    }
    if manifest.classes.is_empty() {
        return Err(IpError::Manifest(
            "at least one [[class]] entry is required".to_string(),
        ));
    }
    let mut kinds = BTreeSet::new();
    for class in &manifest.classes {
        validate_kind(&class.kind)?;
        if !kinds.insert(class.kind.clone()) {
            return Err(IpError::Manifest(format!(
                "duplicate class kind '{}'",
                class.kind
            )));
        }
        if let Some(config) = &class.config {
            validate_rel_path(config, "class config path")?;
        }
    }
    if manifest.libraries.is_empty() {
        return Err(IpError::Manifest(
            "at least one [[library]] entry is required".to_string(),
        ));
    }
    let mut platforms = BTreeSet::new();
    for library in &manifest.libraries {
        if library.platform.trim().is_empty() {
            return Err(IpError::Manifest(
                "library platform must not be empty".to_string(),
            ));
        }
        if !platforms.insert(library.platform.clone()) {
            return Err(IpError::Manifest(format!(
                "duplicate library platform '{}'",
                library.platform
            )));
        }
        validate_rel_path(&library.path, "library path")?;
    }
    Ok(())
}

fn parse_abi(abi: &str) -> Result<(u32, u32), IpError> {
    let Some((major, minor)) = abi.split_once('.') else {
        return Err(IpError::Manifest(format!(
            "ABI '{abi}' must be formatted as major.minor"
        )));
    };
    if minor.contains('.') {
        return Err(IpError::Manifest(format!(
            "ABI '{abi}' must be formatted as major.minor"
        )));
    }
    let major = major
        .parse::<u32>()
        .map_err(|_| IpError::Manifest(format!("ABI '{abi}' has an invalid major version")))?;
    let minor = minor
        .parse::<u32>()
        .map_err(|_| IpError::Manifest(format!("ABI '{abi}' has an invalid minor version")))?;
    Ok((major, minor))
}

pub(crate) fn parse_spec(spec: &str) -> Result<(String, Option<String>), IpError> {
    if spec.is_empty() {
        return Err(IpError::Library("IP name must not be empty".to_string()));
    }
    match spec.split_once('@') {
        Some((name, version)) => {
            if name.is_empty() || version.is_empty() {
                return Err(IpError::Library(format!(
                    "invalid IP specification '{spec}': expected name or name@version"
                )));
            }
            if version.contains('@') {
                return Err(IpError::Library(format!(
                    "invalid IP specification '{spec}': expected name or name@version"
                )));
            }
            Ok((name.to_string(), Some(version.to_string())))
        }
        None => Ok((spec.to_string(), None)),
    }
}

fn validate_id(value: &str, label: &str) -> Result<(), IpError> {
    if value.is_empty() {
        return Err(IpError::Manifest(format!("{label} must not be empty")));
    }
    if value.starts_with('.') {
        return Err(IpError::Manifest(format!(
            "{label} '{value}' must not start with '.'"
        )));
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+'))
    {
        return Err(IpError::Manifest(format!(
            "{label} '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_kind(kind: &str) -> Result<(), IpError> {
    if kind.is_empty() {
        return Err(IpError::Manifest(
            "class kind must not be empty".to_string(),
        ));
    }
    if kind.starts_with('.') {
        return Err(IpError::Manifest(format!(
            "class kind '{kind}' must not start with '.'"
        )));
    }
    if !kind
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(IpError::Manifest(format!(
            "class kind '{kind}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Validate a package-relative path: non-empty, relative, no `..`, no
/// backslash/NUL.
pub fn validate_rel_path(path: &str, label: &str) -> Result<(), IpError> {
    if path.is_empty() {
        return Err(IpError::Package(format!("{label} must not be empty")));
    }
    if path.contains('\\') || path.contains('\0') {
        return Err(IpError::Package(format!(
            "{label} '{path}' contains invalid characters"
        )));
    }
    let mut parts = 0;
    for component in Path::new(path).components() {
        match component {
            Component::Normal(_) => parts += 1,
            _ => {
                return Err(IpError::Package(format!(
                    "{label} '{path}' must be a relative path without '.' or '..'"
                )));
            }
        }
    }
    if parts == 0 {
        return Err(IpError::Package(format!("{label} must not be empty")));
    }
    Ok(())
}

fn relative_path_string(root: &Path, path: &Path) -> Result<String, IpError> {
    let relative = path.strip_prefix(root).map_err(|_| {
        IpError::Package(format!(
            "path '{}' escapes package root '{}'",
            path.display(),
            root.display()
        ))
    })?;
    let text = relative.to_str().ok_or_else(|| {
        IpError::Package(format!(
            "package path '{}' is not valid UTF-8",
            relative.display()
        ))
    })?;
    if text.contains('\n') || text.contains('\r') {
        return Err(IpError::Package(format!(
            "package path '{text}' contains a newline"
        )));
    }
    Ok(text.replace('\\', "/"))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), IpError> {
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?.path());
    }
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(IpError::Package(format!(
                "symlink '{}' is not allowed in an IP package",
                path.display()
            )));
        }
        if metadata.is_dir() {
            collect_files(root, &path, out)?;
        } else if metadata.is_file() {
            let relative = relative_path_string(root, &path)?;
            out.push((relative, path));
        } else {
            return Err(IpError::Package(format!(
                "special file '{}' is not allowed in an IP package",
                path.display()
            )));
        }
    }
    Ok(())
}

fn package_files(root: &Path) -> Result<Vec<(String, PathBuf)>, IpError> {
    if !root.is_dir() {
        return Err(IpError::Package(format!(
            "'{}' is not a directory",
            root.display()
        )));
    }
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    Ok(files)
}

fn is_generated_path(relative: &str) -> bool {
    relative == "install.json" || relative.starts_with("conformance/generated/")
}

/// Canonical package digest (`sha256:<hex>`) over sorted relative paths and
/// per-file SHA-256 digests, excluding generated `install.json` and
/// `conformance/generated/` reports.
pub fn package_digest(root: &Path) -> Result<String, IpError> {
    let files = package_files(root)?;
    let mut canonical = String::new();
    for (relative, path) in files {
        if is_generated_path(&relative) {
            continue;
        }
        let bytes = fs::read(&path)?;
        canonical.push_str(&relative);
        canonical.push('\n');
        canonical.push_str(&sha256_prefixed(&bytes));
        canonical.push('\n');
    }
    Ok(sha256_prefixed(canonical.as_bytes()))
}

fn copy_package_tree(source: &Path, destination: &Path) -> Result<(), IpError> {
    for (relative, path) in package_files(source)? {
        if is_generated_path(&relative) {
            continue;
        }
        let target = destination.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&path, &target)?;
    }
    Ok(())
}

fn validate_plugin_matches(
    manifest: &IpManifest,
    plugin: &LoadedPlugin,
    library: &Path,
) -> Result<(), IpError> {
    let (abi_major, abi_minor) = manifest.abi_version()?;
    if plugin.name != manifest.name {
        return Err(IpError::Package(format!(
            "plugin name '{}' does not match manifest name '{}' in '{}'",
            plugin.name,
            manifest.name,
            library.display()
        )));
    }
    if plugin.version != manifest.version {
        return Err(IpError::Package(format!(
            "plugin version '{}' does not match manifest version '{}' in '{}'",
            plugin.version,
            manifest.version,
            library.display()
        )));
    }
    if plugin.abi_major != abi_major || plugin.abi_minor != abi_minor {
        return Err(IpError::Package(format!(
            "plugin ABI {}.{} does not match manifest ABI {}.{} in '{}'",
            plugin.abi_major,
            plugin.abi_minor,
            abi_major,
            abi_minor,
            library.display()
        )));
    }
    let declared: BTreeSet<&str> = manifest
        .classes
        .iter()
        .map(|class| class.kind.as_str())
        .collect();
    let exported: BTreeSet<&str> = plugin
        .classes
        .iter()
        .map(|class| class.kind.as_str())
        .collect();
    if declared != exported {
        let missing: Vec<&str> = declared.difference(&exported).copied().collect();
        let extra: Vec<&str> = exported.difference(&declared).copied().collect();
        return Err(IpError::Package(format!(
            "declared classes do not match plugin classes (missing: [{}], extra: [{}])",
            missing.join(", "),
            extra.join(", ")
        )));
    }
    Ok(())
}

struct GeneratedReport {
    kind: String,
    json_rel: String,
    json_text: String,
    markdown_rel: String,
    markdown_text: String,
}

fn config_for_class(root: &Path, class: &IpClassSpec) -> Result<serde_json::Value, IpError> {
    let Some(relative) = &class.config else {
        return Ok(serde_json::json!({}));
    };
    validate_rel_path(relative, "class config path")?;
    let path = root.join(relative);
    let metadata = fs::symlink_metadata(&path).map_err(|error| {
        IpError::Package(format!(
            "class '{}' config '{}': {error}",
            class.kind,
            path.display()
        ))
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(IpError::Package(format!(
            "class '{}' config '{}' is not a regular file",
            class.kind,
            path.display()
        )));
    }
    let text = fs::read_to_string(&path)?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        IpError::Package(format!(
            "class '{}' config '{}': invalid JSON: {error}",
            class.kind,
            path.display()
        ))
    })?;
    Ok(value)
}

fn run_conformance(
    root: &Path,
    manifest: &IpManifest,
    plugin: &LoadedPlugin,
) -> Result<Vec<GeneratedReport>, IpError> {
    let mut reports = Vec::with_capacity(manifest.classes.len());
    for spec in &manifest.classes {
        let Some(class) = plugin.class(spec.kind.as_str()) else {
            return Err(IpError::Package(format!(
                "plugin does not export declared class '{}'",
                spec.kind
            )));
        };
        let config = config_for_class(root, spec)?;
        let report = Conformance::new(class.clone()).config(config).run();
        let json_text = report.to_json();
        if !report.passed() {
            let failures: Vec<String> = report
                .cases
                .iter()
                .filter(|case| !case.ok)
                .map(|case| format!("{}: {}", case.name, case.detail))
                .collect();
            return Err(IpError::Package(format!(
                "conformance failed for class '{}': {}",
                spec.kind,
                failures.join("; ")
            )));
        }
        reports.push(GeneratedReport {
            kind: spec.kind.clone(),
            json_rel: format!("conformance/generated/{}-conformance.json", spec.kind),
            json_text,
            markdown_rel: format!("conformance/generated/{}-conformance.md", spec.kind),
            markdown_text: report.to_markdown(),
        });
    }
    Ok(reports)
}

fn write_generated_reports(
    root: &Path,
    reports: &[GeneratedReport],
) -> Result<Vec<IpClassRecord>, IpError> {
    let mut records = Vec::with_capacity(reports.len());
    for report in reports {
        let json_path = root.join(&report.json_rel);
        let markdown_path = root.join(&report.markdown_rel);
        if let Some(parent) = json_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&json_path, report.json_text.as_bytes())?;
        fs::write(&markdown_path, report.markdown_text.as_bytes())?;
        records.push(IpClassRecord {
            kind: report.kind.clone(),
            conformance_json: report.json_rel.clone(),
            conformance_json_digest: sha256_prefixed(report.json_text.as_bytes()),
            conformance_markdown: report.markdown_rel.clone(),
            conformance_markdown_digest: sha256_prefixed(report.markdown_text.as_bytes()),
        });
    }
    Ok(records)
}

fn verify_conformance(root: &Path, record: &InstalledRecord) -> Result<(), IpError> {
    for class in &record.classes {
        validate_rel_path(&class.conformance_json, "conformance JSON path")?;
        validate_rel_path(&class.conformance_markdown, "conformance Markdown path")?;
        let json_path = root.join(&class.conformance_json);
        let json_bytes = fs::read(&json_path).map_err(|error| {
            IpError::Package(format!(
                "read conformance report '{}': {error}",
                json_path.display()
            ))
        })?;
        let json_digest = sha256_prefixed(&json_bytes);
        if json_digest != class.conformance_json_digest {
            return Err(IpError::Package(format!(
                "conformance report '{}' digest mismatch (expected {}, got {})",
                class.conformance_json, class.conformance_json_digest, json_digest
            )));
        }
        let report: serde_json::Value = serde_json::from_slice(&json_bytes).map_err(|error| {
            IpError::Package(format!(
                "parse conformance report '{}': {error}",
                class.conformance_json
            ))
        })?;
        if report.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(IpError::Package(format!(
                "conformance report for class '{}' did not pass",
                class.kind
            )));
        }
        if report.get("kind").and_then(serde_json::Value::as_str) != Some(class.kind.as_str()) {
            return Err(IpError::Package(format!(
                "conformance report '{}' is for a different class",
                class.conformance_json
            )));
        }
        let markdown_path = root.join(&class.conformance_markdown);
        let markdown_bytes = fs::read(&markdown_path).map_err(|error| {
            IpError::Package(format!(
                "read conformance report '{}': {error}",
                markdown_path.display()
            ))
        })?;
        let markdown_digest = sha256_prefixed(&markdown_bytes);
        if markdown_digest != class.conformance_markdown_digest {
            return Err(IpError::Package(format!(
                "conformance report '{}' digest mismatch (expected {}, got {})",
                class.conformance_markdown, class.conformance_markdown_digest, markdown_digest
            )));
        }
    }
    Ok(())
}

fn read_install_record(root: &Path) -> Result<InstalledRecord, IpError> {
    let path = root.join("install.json");
    let text = fs::read_to_string(&path)
        .map_err(|error| IpError::Library(format!("read '{}': {error}", path.display())))?;
    let record: InstalledRecord = serde_json::from_str(&text)
        .map_err(|error| IpError::Library(format!("parse '{}': {error}", path.display())))?;
    if record.schema_version != IP_INSTALL_SCHEMA_VERSION {
        return Err(IpError::Library(format!(
            "unsupported install metadata schema {} in '{}'",
            record.schema_version,
            path.display()
        )));
    }
    validate_id(&record.name, "installed package name")?;
    validate_id(&record.version, "installed package version")?;
    validate_rel_path(&record.library, "installed library path")?;
    Ok(record)
}

fn verify_installed_tree(root: &Path, record: &InstalledRecord) -> Result<IpManifest, IpError> {
    let manifest = load_manifest(root)?;
    if manifest.name != record.name || manifest.version != record.version {
        return Err(IpError::Package(format!(
            "installed manifest {}@{} does not match install record {}@{}",
            manifest.name, manifest.version, record.name, record.version
        )));
    }
    let digest = package_digest(root)?;
    if digest != record.digest {
        return Err(IpError::Package(format!(
            "installed package digest mismatch for {}@{} (expected {}, got {})",
            record.name, record.version, record.digest, digest
        )));
    }
    verify_conformance(root, record)?;
    let expected_classes: BTreeSet<&str> = manifest
        .classes
        .iter()
        .map(|class| class.kind.as_str())
        .collect();
    let recorded_classes: BTreeSet<&str> = record
        .classes
        .iter()
        .map(|class| class.kind.as_str())
        .collect();
    if expected_classes != recorded_classes {
        return Err(IpError::Package(format!(
            "installed conformance classes do not match manifest classes for {}@{}",
            record.name, record.version
        )));
    }
    let host_library = manifest.host_library()?;
    if host_library.path != record.library {
        return Err(IpError::Package(format!(
            "installed library '{}' does not match manifest '{}'",
            record.library, host_library.path
        )));
    }
    let library_path = root.join(&record.library);
    if !library_path.is_file() {
        return Err(IpError::Package(format!(
            "installed library '{}' is missing",
            library_path.display()
        )));
    }
    Ok(manifest)
}

fn load_verified(root: &Path, record: InstalledRecord) -> Result<LoadedIp, IpError> {
    let manifest = verify_installed_tree(root, &record)?;
    let library_path = root.join(&record.library);
    let plugin = load_plugin(&library_path)?;
    validate_plugin_matches(&manifest, &plugin, &library_path)?;
    let evidence = IpEvidence::from_record(&record);
    Ok(LoadedIp {
        record: evidence,
        installed: record,
        plugin,
    })
}

fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Compute the conformance-passing loaded plugin for a package directory
/// without installing it (used by tests and install).
fn load_source_plugin(source: &Path, manifest: &IpManifest) -> Result<LoadedPlugin, IpError> {
    let library = manifest.host_library()?;
    validate_rel_path(&library.path, "library path")?;
    let library_path = source.join(&library.path);
    let metadata = fs::symlink_metadata(&library_path).map_err(|error| {
        IpError::Package(format!("library '{}': {error}", library_path.display()))
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(IpError::Package(format!(
            "library '{}' is not a regular file",
            library_path.display()
        )));
    }
    let plugin = load_plugin(&library_path)?;
    validate_plugin_matches(manifest, &plugin, &library_path)?;
    Ok(plugin)
}

fn class_kinds(plugin: &LoadedPlugin) -> BTreeSet<String> {
    plugin
        .classes
        .iter()
        .map(|class: &ComponentClass| class.kind.clone())
        .collect()
}

fn live_kind_conflicts(
    live_kinds: &BTreeMap<String, usize>,
    classes: &BTreeSet<String>,
) -> Vec<(String, usize)> {
    classes
        .iter()
        .filter_map(|kind| {
            let count = live_kinds.get(kind).copied().unwrap_or(0);
            (count > 0).then(|| (kind.clone(), count))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> IpManifest {
        IpManifest {
            schema_version: 1,
            name: "demo-ip".to_string(),
            version: "1.2.3".to_string(),
            abi: "1.0".to_string(),
            license: "MIT".to_string(),
            source: None,
            description: None,
            classes: vec![IpClassSpec {
                kind: "demo-ip".to_string(),
                config: Some("conformance/default.json".to_string()),
            }],
            libraries: vec![IpLibrarySpec {
                platform: host_platform(),
                path: "lib/libdemo.so".to_string(),
            }],
        }
    }

    #[test]
    fn parses_specs_and_manifest_versions() {
        assert_eq!(
            parse_spec("demo-ip").unwrap(),
            ("demo-ip".to_string(), None)
        );
        assert_eq!(
            parse_spec("demo-ip@1.2.3").unwrap(),
            ("demo-ip".to_string(), Some("1.2.3".to_string()))
        );
        assert!(parse_spec("").is_err());
        assert!(parse_spec("@1.0").is_err());
        assert!(parse_spec("demo@1@2").is_err());
        let manifest = manifest();
        validate_manifest(&manifest).unwrap();
        assert_eq!(manifest.abi_version().unwrap(), (1, 0));
        assert_eq!(manifest.source_label(), "local");
        assert_eq!(manifest.host_library().unwrap().path, "lib/libdemo.so");
    }

    #[test]
    fn rejects_invalid_manifest_fields_and_paths() {
        let mut bad = manifest();
        bad.schema_version = 2;
        assert!(validate_manifest(&bad).is_err());

        let mut bad = manifest();
        bad.classes.push(bad.classes[0].clone());
        assert!(validate_manifest(&bad).is_err());

        let mut bad = manifest();
        bad.name = "../escape".to_string();
        assert!(validate_manifest(&bad).is_err());

        let mut bad = manifest();
        bad.libraries[0].path = "lib/../escape.so".to_string();
        assert!(validate_manifest(&bad).is_err());

        let mut bad = manifest();
        bad.abi = "1".to_string();
        assert!(validate_manifest(&bad).is_err());
        assert!(validate_rel_path("lib/demo.so", "library path").is_ok());
        assert!(validate_rel_path("/abs/lib.so", "library path").is_err());
        assert!(validate_rel_path("./lib.so", "library path").is_err());
    }
}
