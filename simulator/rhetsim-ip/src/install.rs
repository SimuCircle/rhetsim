//! Installed IP record parsing, verification, and loading.

use super::conformance::verify_conformance;
use super::library::LoadedIp;
use super::manifest::{load_manifest, validate_id, validate_rel_path};
use super::model::{InstalledRecord, IpError, IpEvidence, IpManifest, IP_INSTALL_SCHEMA_VERSION};
use super::package::package_digest;
use super::plugin::validate_plugin_matches;
use rhetsim_plugin_host::load_plugin;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn read_install_record(root: &Path) -> Result<InstalledRecord, IpError> {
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

pub(crate) fn verify_installed_tree(
    root: &Path,
    record: &InstalledRecord,
) -> Result<IpManifest, IpError> {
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

pub(crate) fn load_verified(root: &Path, record: InstalledRecord) -> Result<LoadedIp, IpError> {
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

pub(crate) fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
