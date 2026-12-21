//! Generic device-tree writer container.
//!
//! Architecture and device content comes from component [`SystemDescriber`]
//! implementations through the [`SystemDescSink`] contract. This crate only
//! owns the generic tree container: node/property insertion, symbolic phandle
//! resolution and FDT serialization. The generic FDT parser/serializer lives
//! in `rhetsim-fdt`.

use rhetsim_fdt::{Fdt, Node, Property, PropertyKind};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::system_desc::{CellValue, PhandleRef, PropValue, SystemDescSink};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use thiserror::Error;

mod overlay;
pub use overlay::DtbOverlay;

#[derive(Debug, Error)]
pub enum DtbError {
    #[error("{0}")]
    Invalid(String),
    #[error("fdt: {0}")]
    Fdt(#[from] rhetsim_fdt::FdtError),
}

impl DtbError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

struct PendingProperty {
    path: String,
    name: String,
    value: PropValue,
}

/// Generic DTB sink backed by an in-memory FDT tree.
///
/// Components add nodes and properties; symbolic phandle references are
/// resolved to deterministic numeric phandles when the tree is finalized.
pub struct DtbWriter {
    root: Node,
    pending: Vec<PendingProperty>,
    bindings: BTreeMap<String, String>,
}

impl Default for DtbWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl DtbWriter {
    /// Create an empty tree with an empty root node.
    pub fn new() -> Self {
        Self {
            root: Node::new(""),
            pending: Vec::new(),
            bindings: BTreeMap::new(),
        }
    }

    /// Resolve pending properties/phandles and return the finalized tree.
    pub fn build_tree(&self) -> Result<Fdt, DtbError> {
        let mut root = self.root.clone();
        let mut numeric_phandles: BTreeMap<String, u32> = BTreeMap::new();
        let mut max_phandle = 0u32;

        // Pass 1a: collect explicit numeric phandle properties so symbolic
        // allocations never collide with them and references can reuse them.
        for pending in &self.pending {
            if pending.name != "phandle" && pending.name != "linux,phandle" {
                continue;
            }
            if let PropValue::Cells(cells) = &pending.value {
                if let Some(value) = cells.first().copied() {
                    if value != 0 {
                        numeric_phandles.insert(pending.path.clone(), value);
                        max_phandle = max_phandle.max(value);
                    }
                }
            }
        }
        let mut next_phandle = max_phandle.checked_add(1).unwrap_or(1);
        let mut phandles: BTreeMap<String, (String, u32)> = BTreeMap::new();

        // Pass 1b: register symbolic phandles. A property named "phandle"
        // whose value is a single symbolic reference declares the node's
        // phandle key.
        for pending in &self.pending {
            if pending.name != "phandle" && pending.name != "linux,phandle" {
                continue;
            }
            let PropValue::CellRefs(cells) = &pending.value else {
                continue;
            };
            if cells.len() != 1 {
                continue;
            }
            let CellValue::Phandle(reference) = &cells[0] else {
                continue;
            };
            let key = phandle_key(reference);
            if let Some((existing_path, _)) = phandles.get(&key) {
                if existing_path != &pending.path {
                    return Err(DtbError::invalid(format!(
                        "duplicate phandle reference '{key}' on '{existing_path}' and '{}'",
                        pending.path
                    )));
                }
                continue;
            }
            let number = if let Some(existing) = numeric_phandles.get(&pending.path) {
                *existing
            } else {
                let number = next_phandle;
                next_phandle = next_phandle
                    .checked_add(1)
                    .ok_or_else(|| DtbError::invalid("phandle overflow"))?;
                number
            };
            phandles.insert(key, (pending.path.clone(), number));
        }

        // Pass 1c: resolve unit/node bindings registered by describers even
        // when the target node declared its phandle numerically (or not at
        // all, in which case one is allocated and emitted). Only bindings
        // actually referenced by a pending property get a phandle.
        let mut referenced_keys = BTreeSet::new();
        for pending in &self.pending {
            if let PropValue::CellRefs(cells) = &pending.value {
                for cell in cells {
                    if let CellValue::Phandle(reference) = cell {
                        referenced_keys.insert(phandle_key(reference));
                    }
                }
            }
        }
        let mut auto_phandles: Vec<(String, u32)> = Vec::new();
        for (key, path) in &self.bindings {
            if !referenced_keys.contains(key) || phandles.contains_key(key) {
                continue;
            }
            let number = if let Some(existing) = numeric_phandles.get(path) {
                *existing
            } else if let Some((_, existing)) = phandles.values().find(|(p, _)| p == path) {
                *existing
            } else {
                let number = next_phandle;
                next_phandle = next_phandle
                    .checked_add(1)
                    .ok_or_else(|| DtbError::invalid("phandle overflow"))?;
                number
            };
            if !numeric_phandles.contains_key(path)
                && !auto_phandles.iter().any(|(p, _)| p == path)
                && !self.pending.iter().any(|pending| {
                    pending.path == *path
                        && (pending.name == "phandle" || pending.name == "linux,phandle")
                })
            {
                auto_phandles.push((path.clone(), number));
            }
            phandles.insert(key.clone(), (path.clone(), number));
        }
        for (path, number) in auto_phandles {
            let node = node_at_mut(&mut root, &path)?;
            node.set_property(Property::cells("phandle", &[number]));
        }

        // Pass 2: apply properties in insertion order (last write wins).
        for pending in &self.pending {
            let node = node_at_mut(&mut root, &pending.path)?;
            let property = match &pending.value {
                PropValue::Empty => Property::empty(&pending.name),
                PropValue::Cells(cells) => Property::cells(&pending.name, cells),
                PropValue::CellRefs(cells) => {
                    let mut values = Vec::with_capacity(cells.len());
                    for cell in cells {
                        match cell {
                            CellValue::Cell(value) => values.push(*value),
                            CellValue::Phandle(reference) => {
                                let key = phandle_key(reference);
                                let (_, number) = phandles.get(&key).ok_or_else(|| {
                                    DtbError::invalid(format!(
                                        "unresolved phandle reference '{key}' at {}:{}",
                                        pending.path, pending.name
                                    ))
                                })?;
                                values.push(*number);
                            }
                        }
                    }
                    Property::cells(&pending.name, &values)
                }
                PropValue::String(value) => Property::string(&pending.name, value),
                PropValue::Strings(values) => {
                    let mut bytes = Vec::new();
                    for value in values {
                        bytes.extend_from_slice(value.as_bytes());
                        bytes.push(0);
                    }
                    Property::new(&pending.name, bytes, PropertyKind::Strings)
                }
                PropValue::Bytes(bytes) => Property::bytes(&pending.name, bytes.clone()),
            };
            node.set_property(property);
        }

        Ok(Fdt::new(root))
    }

    /// Resolve and serialize the tree as a DTB blob.
    pub fn build(&self) -> Result<Vec<u8>, DtbError> {
        Ok(self.build_tree()?.to_bytes()?)
    }

    /// Resolve and print the tree as DTS.
    pub fn build_dts(&self) -> Result<String, DtbError> {
        Ok(self.build_tree()?.to_dts())
    }
}

fn phandle_key(reference: &PhandleRef) -> String {
    match reference {
        PhandleRef::Unit(unit) => format!("unit:{unit}"),
        PhandleRef::Node { unit, name } => format!("node:{unit}/{name}"),
    }
}

impl SystemDescSink for DtbWriter {
    fn add_node(&mut self, path: &str) -> RhetResult<()> {
        if !path.starts_with('/') {
            return Err(RhetError::InvalidConfig(format!(
                "DTB node path must start with '/': '{path}'"
            )));
        }
        let mut node = &mut self.root;
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            if node.child(segment).is_none() {
                node.add_child(Node::new(segment));
            }
            node = node
                .child_mut(segment)
                .ok_or_else(|| RhetError::Internal(format!("node '{segment}' was just created")))?;
        }
        Ok(())
    }

    fn set_property(&mut self, path: &str, name: &str, value: PropValue) -> RhetResult<()> {
        if let Err(error) = node_at(&self.root, path) {
            return Err(RhetError::InvalidConfig(format!(
                "DTB property target '{path}' does not exist: {error}"
            )));
        }
        self.pending.push(PendingProperty {
            path: path.to_string(),
            name: name.to_string(),
            value,
        });
        Ok(())
    }

    fn add_acpi_table(&mut self, _signature: [u8; 4], _table: Vec<u8>) -> RhetResult<()> {
        Err(RhetError::InvalidConfig(
            "DTB sink does not accept ACPI tables".to_string(),
        ))
    }

    fn bind_unit(&mut self, unit_id: &str, path: &str) {
        self.bindings
            .insert(format!("unit:{unit_id}"), path.to_string());
    }

    fn bind_node(&mut self, unit_id: &str, name: &str, path: &str) {
        self.bindings
            .insert(format!("node:{unit_id}/{name}"), path.to_string());
    }
}

fn node_at<'a>(root: &'a Node, path: &str) -> Result<&'a Node, DtbError> {
    let mut node = root;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        node = node
            .child(segment)
            .ok_or_else(|| DtbError::invalid(format!("unknown node '{path}'")))?;
    }
    Ok(node)
}

fn node_at_mut<'a>(root: &'a mut Node, path: &str) -> Result<&'a mut Node, DtbError> {
    let mut node = root;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        node = node
            .child_mut(segment)
            .ok_or_else(|| DtbError::invalid(format!("unknown node '{path}'")))?;
    }
    Ok(node)
}

/// Convenience for callers that have a DTB file rather than bytes.
pub fn read_dtb(path: &Path) -> Result<Fdt, DtbError> {
    let data = std::fs::read(path)
        .map_err(|error| DtbError::invalid(format!("read {}: {error}", path.display())))?;
    Ok(Fdt::parse(&data)?)
}
