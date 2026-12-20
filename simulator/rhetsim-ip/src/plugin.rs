//! Dynamic plugin matching and source-package loading helpers.

use super::manifest::validate_rel_path;
use super::model::{IpError, IpManifest};
use rhetsim_kit::ComponentClass;
use rhetsim_plugin_host::{load_plugin, LoadedPlugin};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub(super) fn validate_plugin_matches(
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

/// Compute the conformance-passing loaded plugin for a package directory
/// without installing it (used by tests and install).
pub(crate) fn load_source_plugin(
    source: &Path,
    manifest: &IpManifest,
) -> Result<LoadedPlugin, IpError> {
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

pub(crate) fn class_kinds(plugin: &LoadedPlugin) -> BTreeSet<String> {
    plugin
        .classes
        .iter()
        .map(|class: &ComponentClass| class.kind.clone())
        .collect()
}

pub(crate) fn live_kind_conflicts(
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
