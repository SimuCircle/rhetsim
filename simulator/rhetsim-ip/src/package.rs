//! IP package file scanning, digesting, and tree copy helpers.

use super::model::IpError;
use rhetsim_core::digest::sha256_prefixed;
use std::fs;
use std::path::{Path, PathBuf};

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

pub(crate) fn copy_package_tree(source: &Path, destination: &Path) -> Result<(), IpError> {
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
