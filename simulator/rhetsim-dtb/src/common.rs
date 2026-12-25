//! Shared helpers for the DTB writer and overlay sinks.

use crate::DtbError;
use rhetsim_fdt::{Node, Property};
use rhetsim_kit::system_desc::{CellValue, PhandleRef, PropValue};

pub(crate) struct PendingProperty {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) value: PropValue,
    /// The property already existed on a board node before an overlay;
    /// only overwrite it if a symbolic reference relocated to a new node.
    pub(crate) preserve_existing: bool,
}

pub(crate) fn phandle_key(reference: &PhandleRef) -> String {
    match reference {
        PhandleRef::Unit(unit) => format!("unit:{unit}"),
        PhandleRef::Node { unit, name } => format!("node:{unit}/{name}"),
    }
}

pub(crate) fn node_at<'a>(root: &'a Node, path: &str) -> Result<&'a Node, DtbError> {
    let mut node = root;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        node = node
            .child(segment)
            .ok_or_else(|| DtbError::invalid(format!("unknown node '{path}'")))?;
    }
    Ok(node)
}

pub(crate) fn node_at_mut<'a>(root: &'a mut Node, path: &str) -> Result<&'a mut Node, DtbError> {
    let mut node = root;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        node = node
            .child_mut(segment)
            .ok_or_else(|| DtbError::invalid(format!("unknown node '{path}'")))?;
    }
    Ok(node)
}

/// Build a property for non-reference values (cell arrays, strings, bytes).
pub(crate) fn plain_property(name: &str, value: &PropValue) -> Option<Property> {
    match value {
        PropValue::Empty => Some(Property::empty(name)),
        PropValue::Cells(cells) => Some(Property::cells(name, cells)),
        PropValue::String(value) => Some(Property::string(name, value)),
        PropValue::Strings(values) => {
            let mut bytes = Vec::new();
            for value in values {
                bytes.extend_from_slice(value.as_bytes());
                bytes.push(0);
            }
            Some(Property::new(
                name,
                bytes,
                rhetsim_fdt::PropertyKind::Strings,
            ))
        }
        PropValue::Bytes(bytes) => Some(Property::bytes(name, bytes.clone())),
        PropValue::CellRefs(_) => None,
    }
}

/// Build a property whose symbolic phandle cells are supplied by `resolve`.
pub(crate) fn property_with_cells<F>(
    name: &str,
    cells: &[CellValue],
    mut resolve: F,
) -> Result<Property, DtbError>
where
    F: FnMut(&PhandleRef) -> Result<u32, DtbError>,
{
    let mut values = Vec::with_capacity(cells.len());
    for cell in cells {
        values.push(match cell {
            CellValue::Cell(value) => *value,
            CellValue::Phandle(reference) => resolve(reference)?,
        });
    }
    Ok(Property::cells(name, &values))
}

pub(crate) fn bind_unit_key(unit_id: &str) -> String {
    format!("unit:{unit_id}")
}

pub(crate) fn bind_node_key(unit_id: &str, name: &str) -> String {
    format!("node:{unit_id}/{name}")
}
