//! IP manifest parsing and path/spec validation.

use super::model::{IpError, IpManifest, IP_MANIFEST_SCHEMA_VERSION};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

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

pub(super) fn parse_abi(abi: &str) -> Result<(u32, u32), IpError> {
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

pub fn parse_spec(spec: &str) -> Result<(String, Option<String>), IpError> {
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

pub(crate) fn validate_id(value: &str, label: &str) -> Result<(), IpError> {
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
