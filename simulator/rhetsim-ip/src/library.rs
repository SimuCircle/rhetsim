//! Local IP library store: install, list, remove and verified load.

use crate::{
    copy_package_tree, load_manifest, load_source_plugin, load_verified, now_unix_ns,
    package_digest, parse_spec, read_install_record, run_conformance, validate_id,
    verify_installed_tree, write_generated_reports, InstalledRecord, IpAuditRecord, IpError,
    IpEvidence, IP_INSTALL_SCHEMA_VERSION, IP_LIBRARY_ENV,
};
use rhetsim_plugin_host::LoadedPlugin;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A verified, loaded IP package (library handle + classes + metadata).
#[derive(Debug)]
pub struct LoadedIp {
    /// Canonical evidence record.
    pub record: IpEvidence,
    /// Installed metadata.
    pub installed: InstalledRecord,
    /// Dynamic plugin classes.
    pub plugin: LoadedPlugin,
}

/// Successful install result.
#[derive(Clone, Debug, Serialize)]
pub struct InstalledOutcome {
    /// Installed package metadata.
    pub package: InstalledRecord,
    /// Whether the identical package was already installed.
    pub already_installed: bool,
}

/// Persistent local IP library rooted at `root`.
#[derive(Clone, Debug)]
pub struct IpLibrary {
    root: PathBuf,
}

impl IpLibrary {
    /// Library rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Open the default library (`RHETSIM_IP_DIR`, else XDG data dir).
    pub fn open_default() -> Result<Self, IpError> {
        if let Some(dir) = std::env::var_os(IP_LIBRARY_ENV) {
            if !dir.is_empty() {
                return Ok(Self::new(PathBuf::from(dir)));
            }
        }
        if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
            if !dir.is_empty() {
                return Ok(Self::new(PathBuf::from(dir).join("rhetsim/ip")));
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            if !home.is_empty() {
                return Ok(Self::new(
                    PathBuf::from(home).join(".local/share/rhetsim/ip"),
                ));
            }
        }
        Err(IpError::Library(
            "cannot determine the local IP library directory; set RHETSIM_IP_DIR".to_string(),
        ))
    }

    /// Library root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// List installed packages, sorted by name/version/digest.
    pub fn list(&self) -> Result<Vec<InstalledRecord>, IpError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        if !self.root.is_dir() {
            return Err(IpError::Library(format!(
                "library root '{}' is not a directory",
                self.root.display()
            )));
        }
        let mut records = Vec::new();
        for name_entry in fs::read_dir(&self.root)? {
            let name_path = name_entry?.path();
            let metadata = fs::symlink_metadata(&name_path)?;
            if !metadata.is_dir() {
                continue;
            }
            let Some(name) = name_path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            for version_entry in fs::read_dir(&name_path)? {
                let version_path = version_entry?.path();
                let metadata = fs::symlink_metadata(&version_path)?;
                if !metadata.is_dir() {
                    continue;
                }
                let Some(version) = version_path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if version.starts_with('.') || !version_path.join("install.json").is_file() {
                    continue;
                }
                let record = read_install_record(&version_path)?;
                if record.name != name || record.version != version {
                    return Err(IpError::Library(format!(
                        "installed metadata '{}' does not match directory '{}@{}'",
                        version_path.display(),
                        name,
                        version
                    )));
                }
                records.push(record);
            }
        }
        records.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.version.cmp(&right.version))
                .then_with(|| left.digest.cmp(&right.digest))
        });
        Ok(records)
    }

    /// Machine-readable library listing (`library` + `installed`).
    pub fn list_output(&self) -> Result<Value, IpError> {
        Ok(json!({
            "library": self.root.display().to_string(),
            "installed": self.list()?,
        }))
    }

    /// Validate, conformance-gate and install `source` into the library.
    pub fn install(&self, source: &Path) -> Result<InstalledOutcome, IpError> {
        let manifest = load_manifest(source)?;
        let digest = package_digest(source)?;
        let name_root = self.root.join(&manifest.name);
        let destination = name_root.join(&manifest.version);
        if destination.exists() {
            let record = read_install_record(&destination)?;
            if record.digest == digest {
                verify_installed_tree(&destination, &record)?;
                return Ok(InstalledOutcome {
                    package: record,
                    already_installed: true,
                });
            }
            return Err(IpError::Library(format!(
                "IP {}@{} is already installed with digest {} (new package digest {})",
                manifest.name, manifest.version, record.digest, digest
            )));
        }

        let plugin = load_source_plugin(source, &manifest)?;
        let reports = run_conformance(source, &manifest, &plugin)?;
        fs::create_dir_all(&name_root)?;
        let temporary = name_root.join(format!(".tmp-{}-{}", std::process::id(), now_unix_ns()));
        if temporary.exists() {
            fs::remove_dir_all(&temporary)?;
        }
        fs::create_dir_all(&temporary)?;

        let staged = (|| -> Result<InstalledRecord, IpError> {
            copy_package_tree(source, &temporary)?;
            let classes = write_generated_reports(&temporary, &reports)?;
            let host_library = manifest.host_library()?.clone();
            let origin = fs::canonicalize(source)
                .unwrap_or_else(|_| source.to_path_buf())
                .display()
                .to_string();
            let record = InstalledRecord {
                schema_version: IP_INSTALL_SCHEMA_VERSION,
                name: manifest.name.clone(),
                version: manifest.version.clone(),
                digest,
                abi: manifest.abi.clone(),
                license: manifest.license.clone(),
                source: manifest.source_label().to_string(),
                platform: host_library.platform,
                library: host_library.path,
                origin,
                installed_at_unix_ns: now_unix_ns(),
                classes,
            };
            let text = serde_json::to_string_pretty(&record)? + "\n";
            fs::write(temporary.join("install.json"), text)?;
            if destination.exists() {
                return Err(IpError::Library(format!(
                    "IP {}@{} was installed concurrently",
                    record.name, record.version
                )));
            }
            fs::rename(&temporary, &destination)?;
            Ok(record)
        })();
        let record = match staged {
            Ok(record) => record,
            Err(error) => {
                let _ = fs::remove_dir_all(&temporary);
                return Err(error);
            }
        };
        self.append_audit(&IpAuditRecord {
            action: "install".to_string(),
            name: record.name.clone(),
            version: record.version.clone(),
            digest: record.digest.clone(),
            source: record.source.clone(),
            license: record.license.clone(),
            at_unix_ns: now_unix_ns(),
        })?;
        Ok(InstalledOutcome {
            package: record,
            already_installed: false,
        })
    }

    /// Remove an installed package by `name` or `name@version`.
    pub fn remove(&self, spec: &str) -> Result<InstalledRecord, IpError> {
        let (record, directory) = self.find_installed(spec)?;
        fs::remove_dir_all(&directory)?;
        if let Some(parent) = directory.parent() {
            if parent != self.root {
                let empty = fs::read_dir(parent)
                    .map(|mut entries| entries.next().is_none())
                    .unwrap_or(false);
                if empty {
                    let _ = fs::remove_dir(parent);
                }
            }
        }
        self.append_audit(&IpAuditRecord {
            action: "remove".to_string(),
            name: record.name.clone(),
            version: record.version.clone(),
            digest: record.digest.clone(),
            source: record.source.clone(),
            license: record.license.clone(),
            at_unix_ns: now_unix_ns(),
        })?;
        Ok(record)
    }

    /// Verify and load an installed package by `name` or `name@version`.
    pub fn load(&self, spec: &str) -> Result<LoadedIp, IpError> {
        let (record, directory) = self.find_installed(spec)?;
        load_verified(&directory, record)
    }

    /// Find one installed package and its directory.
    pub fn find_installed(&self, spec: &str) -> Result<(InstalledRecord, PathBuf), IpError> {
        let (name, version) = parse_spec(spec)?;
        validate_id(&name, "IP name")?;
        if let Some(version) = &version {
            validate_id(version, "IP version")?;
        }
        let mut matches: Vec<InstalledRecord> = self
            .list()?
            .into_iter()
            .filter(|record| {
                record.name == name
                    && version
                        .as_deref()
                        .is_none_or(|version| record.version == version)
            })
            .collect();
        match matches.len() {
            0 => Err(IpError::Library(format!(
                "IP '{spec}' is not installed in '{}'",
                self.root.display()
            ))),
            1 => {
                let record = matches.remove(0);
                let directory = self.root.join(&record.name).join(&record.version);
                Ok((record, directory))
            }
            _ => Err(IpError::Library(format!(
                "multiple versions of IP '{name}' are installed; specify {name}@<version>"
            ))),
        }
    }

    fn append_audit(&self, record: &IpAuditRecord) -> Result<(), IpError> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join("audit.jsonl");
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let line = serde_json::to_string(record)?;
        writeln!(file, "{line}")?;
        Ok(())
    }
}
