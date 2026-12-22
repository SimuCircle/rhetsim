//! Session-scoped IP registry and load/unload state.

use crate::{
    class_kinds, live_kind_conflicts, parse_spec, validate_id, InstalledOutcome, InstalledRecord,
    IpAuditEvidence, IpError, IpEvidence, IpLibrary, LoadedIp,
};
use rhetsim_kit::ComponentCatalog;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// Session-scoped view of the local IP library: installed package access,
/// loaded packages and audit entries. Loaded classes are registered in the
/// runtime's shared [`ComponentCatalog`].
pub struct IpSession {
    library: IpLibrary,
    loaded: Vec<Arc<LoadedIp>>,
    packages: Vec<IpEvidence>,
    preloaded: Vec<IpEvidence>,
    audit: Vec<IpAuditEvidence>,
    reserved_kinds: BTreeSet<String>,
}

impl IpSession {
    /// Create a session view over `library`, with optional preloaded packages
    /// (for example from `--ip`) and class kinds reserved by built-in/static
    /// plugins.
    pub fn new(
        library: IpLibrary,
        preloaded: Vec<Arc<LoadedIp>>,
        reserved_kinds: BTreeSet<String>,
    ) -> Self {
        let mut packages = Vec::new();
        let mut initial = Vec::new();
        for loaded in &preloaded {
            if !packages.contains(&loaded.record) {
                packages.push(loaded.record.clone());
            }
            if !initial.contains(&loaded.record) {
                initial.push(loaded.record.clone());
            }
        }
        Self {
            library,
            loaded: preloaded,
            packages,
            preloaded: initial,
            audit: Vec::new(),
            reserved_kinds,
        }
    }

    /// Underlying local library.
    pub fn library(&self) -> &IpLibrary {
        &self.library
    }

    /// Packages preloaded at session start (for startup events/evidence).
    pub fn preloaded_records(&self) -> Vec<IpEvidence> {
        self.preloaded.clone()
    }

    /// Currently loaded packages.
    pub fn loaded_records(&self) -> Vec<IpEvidence> {
        self.loaded
            .iter()
            .map(|loaded| loaded.record.clone())
            .collect()
    }

    /// `ip list` output: library path, installed packages and loaded packages.
    pub fn list_output(&self) -> Result<Value, IpError> {
        let mut output = self.library.list_output()?;
        if let Some(object) = output.as_object_mut() {
            object.insert("loaded".to_string(), json!(self.loaded_records()));
        }
        Ok(output)
    }

    /// Install a package into the library and record a session audit entry.
    pub fn install(&mut self, source: &Path) -> Result<InstalledOutcome, IpError> {
        let outcome = self.library.install(source)?;
        if !outcome.already_installed {
            self.audit.push(IpAuditEvidence {
                action: "install".to_string(),
                name: outcome.package.name.clone(),
                version: outcome.package.version.clone(),
                digest: outcome.package.digest.clone(),
                source: outcome.package.source.clone(),
                license: outcome.package.license.clone(),
            });
        }
        Ok(outcome)
    }

    /// Remove an installed package and record a session audit entry.
    pub fn remove(&mut self, spec: &str) -> Result<InstalledRecord, IpError> {
        let record = self.library.remove(spec)?;
        self.audit.push(IpAuditEvidence {
            action: "remove".to_string(),
            name: record.name.clone(),
            version: record.version.clone(),
            digest: record.digest.clone(),
            source: record.source.clone(),
            license: record.license.clone(),
        });
        Ok(record)
    }

    /// Verify and load an installed package into this session, registering
    /// its classes in `catalog`. Registration is rolled back when the catalog
    /// rejects a class.
    pub fn load(
        &mut self,
        spec: &str,
        catalog: &mut ComponentCatalog,
    ) -> Result<IpEvidence, IpError> {
        let loaded = Arc::new(self.library.load(spec)?);
        let record = loaded.record.clone();
        if self.loaded.iter().any(|existing| {
            existing.installed.name == loaded.installed.name
                && existing.installed.version == loaded.installed.version
                && existing.installed.digest == loaded.installed.digest
        }) {
            return Err(IpError::Library(format!(
                "IP {}@{} is already loaded",
                record.name, record.version
            )));
        }
        let kinds = class_kinds(&loaded.plugin);
        let reserved: Vec<String> = kinds
            .iter()
            .filter(|kind| self.reserved_kinds.contains(kind.as_str()))
            .cloned()
            .collect();
        if !reserved.is_empty() {
            return Err(IpError::Library(format!(
                "IP {}@{} conflicts with existing class kind(s): {}",
                record.name,
                record.version,
                reserved.join(", ")
            )));
        }
        let loaded_kinds: BTreeSet<String> = self
            .loaded
            .iter()
            .flat_map(|existing| class_kinds(&existing.plugin))
            .collect();
        let conflicts: Vec<String> = kinds
            .iter()
            .filter(|kind| loaded_kinds.contains(*kind))
            .cloned()
            .collect();
        if !conflicts.is_empty() {
            return Err(IpError::Library(format!(
                "IP {}@{} conflicts with loaded class kind(s): {}",
                record.name,
                record.version,
                conflicts.join(", ")
            )));
        }
        if let Some(existing) = kinds
            .iter()
            .find(|kind| catalog.get(kind.as_str()).is_some())
        {
            return Err(IpError::Library(format!(
                "IP {}@{} conflicts with existing catalog class kind '{}'",
                record.name, record.version, existing
            )));
        }
        if let Err(error) = loaded.plugin.insert_into(catalog) {
            for kind in &kinds {
                catalog.remove(kind);
            }
            return Err(IpError::Plugin(error));
        }
        if !self.packages.contains(&record) {
            self.packages.push(record.clone());
        }
        self.loaded.push(loaded);
        Ok(record)
    }

    /// Unload a package from this session, removing its classes from
    /// `catalog`; fails when any class has a live instance.
    pub fn unload(
        &mut self,
        spec: &str,
        live_kinds: &BTreeMap<String, usize>,
        catalog: &mut ComponentCatalog,
    ) -> Result<IpEvidence, IpError> {
        let (name, version) = parse_spec(spec)?;
        validate_id(&name, "IP name")?;
        if let Some(version) = &version {
            validate_id(version, "IP version")?;
        }
        let matches: Vec<usize> = self
            .loaded
            .iter()
            .enumerate()
            .filter(|(_, loaded)| {
                loaded.installed.name == name
                    && version
                        .as_deref()
                        .is_none_or(|version| loaded.installed.version == version)
            })
            .map(|(index, _)| index)
            .collect();
        let index = match matches.len() {
            0 => {
                return Err(IpError::Library(format!("IP '{spec}' is not loaded")));
            }
            1 => matches[0],
            _ => {
                return Err(IpError::Library(format!(
                    "multiple versions of IP '{name}' are loaded; specify {name}@<version>"
                )));
            }
        };
        let kinds = class_kinds(&self.loaded[index].plugin);
        let busy = live_kind_conflicts(live_kinds, &kinds);
        if !busy.is_empty() {
            let detail: Vec<String> = busy
                .into_iter()
                .map(|(kind, count)| format!("{kind} ({count} live)"))
                .collect();
            return Err(IpError::Library(format!(
                "IP '{spec}' still has live instance(s): {}; unload requires zero live instances",
                detail.join(", ")
            )));
        }
        let loaded = self.loaded.remove(index);
        for kind in class_kinds(&loaded.plugin) {
            catalog.remove(&kind);
        }
        Ok(loaded.record.clone())
    }

    /// Canonical evidence section, or `None` when no IPs/audit are involved.
    pub fn evidence(&self) -> Option<Value> {
        if self.loaded.is_empty() && self.packages.is_empty() && self.audit.is_empty() {
            return None;
        }
        Some(json!({
            "loaded": self.loaded_records(),
            "packages": self.packages,
            "audit": self.audit,
        }))
    }
}
