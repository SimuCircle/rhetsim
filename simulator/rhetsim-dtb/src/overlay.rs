//! Generic device-tree overlay sink over an existing FDT tree.
//!
//! Component [`SystemDescriber`](rhetsim_kit::system_desc::SystemDescriber)
//! contributions are applied to a prebuilt (board-provided) tree without
//! overwriting existing board properties: missing nodes are created and
//! newly described properties are added. Symbolic phandle references resolve
//! to existing phandles when the target node already exists, and
//! phandle-bearing properties are updated after all contributions are known.

use rhetsim_fdt::{Fdt, Node, Property};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::system_desc::{CellValue, PhandleRef, PropValue, SystemDescSink};
use std::collections::{BTreeMap, BTreeSet};

use crate::common::{
    bind_node_key, bind_unit_key, node_at, node_at_mut, phandle_key, plain_property,
    property_with_cells, PendingProperty,
};
use crate::DtbError;

/// Overlay sink backed by an existing FDT tree.
pub struct DtbOverlay {
    root: Node,
    created_nodes: BTreeSet<String>,
    bindings: BTreeMap<String, String>,
    pending: Vec<PendingProperty>,
    phandles: BTreeMap<String, u32>,
    next_phandle: u32,
    mem_reserve: Vec<(u64, u64)>,
    boot_cpuid_phys: u32,
}

impl DtbOverlay {
    /// Create an overlay over existing FDT bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self, DtbError> {
        let fdt = Fdt::parse(data)?;
        Ok(Self::from_fdt(&fdt))
    }

    /// Create an overlay over an existing parsed tree.
    pub fn from_fdt(fdt: &Fdt) -> Self {
        let max = max_phandle(&fdt.root, 0);
        Self {
            root: fdt.root.clone(),
            created_nodes: BTreeSet::new(),
            bindings: BTreeMap::new(),
            pending: Vec::new(),
            phandles: BTreeMap::new(),
            next_phandle: max.saturating_add(1).max(1),
            mem_reserve: fdt.mem_reserve.clone(),
            boot_cpuid_phys: fdt.boot_cpuid_phys,
        }
    }

    /// Finalize the overlay, resolving queued symbolic phandle properties.
    pub fn finish(mut self) -> Result<Fdt, DtbError> {
        let pending = std::mem::take(&mut self.pending);
        for item in pending {
            if item.preserve_existing && !self.references_created_node(&item.value) {
                continue;
            }
            let property = self.resolve_property(&item.name, &item.value)?;
            let node = node_at_mut(&mut self.root, &item.path)?;
            node.set_property(property);
        }
        Ok(Fdt {
            root: self.root,
            mem_reserve: self.mem_reserve,
            boot_cpuid_phys: self.boot_cpuid_phys,
        })
    }

    fn references_created_node(&self, value: &PropValue) -> bool {
        let PropValue::CellRefs(cells) = value else {
            return false;
        };
        cells.iter().any(|cell| match cell {
            CellValue::Phandle(reference) => self
                .bindings
                .get(&phandle_key(reference))
                .is_some_and(|path| self.created_nodes.contains(path)),
            CellValue::Cell(_) => false,
        })
    }

    /// Finalize and serialize the overlaid tree as DTB bytes.
    pub fn finish_bytes(self) -> Result<Vec<u8>, DtbError> {
        Ok(self.finish()?.to_bytes()?)
    }

    fn node_exists(&self, path: &str) -> bool {
        node_at(&self.root, path).is_ok()
    }

    fn node_phandle(&self, path: &str) -> Option<u32> {
        let node = node_at(&self.root, path).ok()?;
        node.cells("phandle")
            .and_then(|cells| cells.first().copied())
            .or_else(|| {
                node.cells("linux,phandle")
                    .and_then(|cells| cells.first().copied())
            })
    }

    fn phandle_for_path(&mut self, path: &str) -> Result<u32, DtbError> {
        if let Some(existing) = self.node_phandle(path) {
            self.phandles.insert(path.to_string(), existing);
            return Ok(existing);
        }
        if let Some(number) = self.phandles.get(path) {
            return Ok(*number);
        }
        let number = self.next_phandle;
        self.next_phandle = number
            .checked_add(1)
            .ok_or_else(|| DtbError::invalid("phandle overflow"))?;
        self.phandles.insert(path.to_string(), number);
        let node = node_at_mut(&mut self.root, path)?;
        node.set_property(Property::cells("phandle", &[number]));
        Ok(number)
    }

    fn resolve_phandle(&mut self, reference: &PhandleRef) -> Result<u32, DtbError> {
        let key = phandle_key(reference);
        let path =
            self.bindings.get(&key).cloned().ok_or_else(|| {
                DtbError::invalid(format!("unresolved phandle reference '{key}'"))
            })?;
        if !self.node_exists(&path) {
            return Err(DtbError::invalid(format!(
                "phandle reference '{key}' targets missing node '{path}'"
            )));
        }
        self.phandle_for_path(&path)
    }

    fn resolve_property(&mut self, name: &str, value: &PropValue) -> Result<Property, DtbError> {
        match value {
            PropValue::CellRefs(cells) => {
                property_with_cells(name, cells, |reference| self.resolve_phandle(reference))
            }
            other => plain_property(name, other)
                .ok_or_else(|| DtbError::invalid(format!("unsupported property '{name}'"))),
        }
    }
}

impl SystemDescSink for DtbOverlay {
    fn add_node(&mut self, path: &str) -> RhetResult<()> {
        if !path.starts_with('/') {
            return Err(RhetError::InvalidConfig(format!(
                "DTB node path must start with '/': '{path}'"
            )));
        }
        let mut current = String::new();
        let mut node = &mut self.root;
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            current.push('/');
            current.push_str(segment);
            if node.child(segment).is_none() {
                node.add_child(Node::new(segment));
                self.created_nodes.insert(current.clone());
            }
            node = node
                .child_mut(segment)
                .ok_or_else(|| RhetError::Internal(format!("node '{segment}' was just created")))?;
        }
        Ok(())
    }

    fn set_property(&mut self, path: &str, name: &str, value: PropValue) -> RhetResult<()> {
        if !self.node_exists(path) {
            return Err(RhetError::InvalidConfig(format!(
                "DTB property target '{path}' does not exist"
            )));
        }
        if name == "phandle" {
            if let PropValue::CellRefs(cells) = &value {
                if cells.len() == 1 {
                    if let CellValue::Phandle(reference) = &cells[0] {
                        self.bindings
                            .insert(phandle_key(reference), path.to_string());
                        if self.node_phandle(path).is_some() {
                            return Ok(());
                        }
                        self.phandle_for_path(path).map_err(|error| {
                            RhetError::InvalidConfig(format!("DTB overlay: {error}"))
                        })?;
                        return Ok(());
                    }
                }
            }
        }
        let created = self.created_nodes.contains(path);
        let existing = node_at(&self.root, path)
            .ok()
            .and_then(|node| node.property(name))
            .is_some();
        let preserve_existing = existing && !created;
        let has_refs = matches!(value, PropValue::CellRefs(ref cells)
            if cells.iter().any(|cell| matches!(cell, CellValue::Phandle(_))));
        if has_refs {
            self.pending.push(PendingProperty {
                path: path.to_string(),
                name: name.to_string(),
                value,
                preserve_existing,
            });
            return Ok(());
        }
        if preserve_existing {
            return Ok(());
        }
        let property = match &value {
            PropValue::CellRefs(cells) => property_with_cells(name, cells, |_| Ok(0))
                .map_err(|error| RhetError::InvalidConfig(format!("DTB overlay: {error}")))?,
            other => plain_property(name, other).ok_or_else(|| {
                RhetError::InvalidConfig(format!("DTB overlay: unsupported '{name}'"))
            })?,
        };
        let node = node_at_mut(&mut self.root, path)
            .map_err(|error| RhetError::InvalidConfig(format!("DTB overlay: {error}")))?;
        node.set_property(property);
        Ok(())
    }

    fn add_acpi_table(&mut self, _signature: [u8; 4], _table: Vec<u8>) -> RhetResult<()> {
        Err(RhetError::InvalidConfig(
            "DTB overlay does not accept ACPI tables".to_string(),
        ))
    }

    fn bind_unit(&mut self, unit_id: &str, path: &str) {
        self.bindings
            .insert(bind_unit_key(unit_id), path.to_string());
    }

    fn bind_node(&mut self, unit_id: &str, name: &str, path: &str) {
        self.bindings
            .insert(bind_node_key(unit_id, name), path.to_string());
    }
}

fn max_phandle(node: &Node, mut max: u32) -> u32 {
    for property in ["phandle", "linux,phandle"] {
        if let Some(value) = node
            .cells(property)
            .and_then(|cells| cells.first().copied())
        {
            max = max.max(value);
        }
    }
    for child in &node.children {
        max = max_phandle(child, max);
    }
    max
}
