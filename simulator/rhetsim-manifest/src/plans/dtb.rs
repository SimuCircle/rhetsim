//! Device tree helpers for manifest validation.
//!
//! The generic FDT parser/serializer lives in `rhetsim-fdt`; this module keeps
//! the manifest-facing helper that reads `riscv,isa` from `/cpus`.

pub use rhetsim_fdt::{ChosenPatch, Fdt, FdtError, Node, Property, PropertyKind};
use std::path::Path;

/// One CPU node's identity and ISA claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuIsaEntry {
    /// Hart id from `reg` when the node provides one or two cells.
    pub reg: Option<u64>,
    /// `riscv,isa` string when the node advertises one.
    pub isa: Option<String>,
}

/// Collect the `riscv,isa` string(s) advertised by every CPU node.
///
/// Returns one entry per CPU. An empty vector means the DTB has no CPU ISA
/// property (an old or non-RISC-V tree).
pub fn read_cpu_isa(data: &[u8]) -> Result<Vec<String>, String> {
    Ok(read_cpu_isa_entries(data)?
        .into_iter()
        .filter_map(|entry| entry.isa)
        .collect())
}

/// Collect one entry per CPU node with its `reg` (hart id) and `riscv,isa`.
///
/// The CPU-node predicate matches [`count_cpu_nodes`]: typed
/// `device_type = "cpu"` nodes win; otherwise children named `cpu@...` are
/// used, so `cpu-map` and other children are never included.
pub fn read_cpu_isa_entries(data: &[u8]) -> Result<Vec<CpuIsaEntry>, String> {
    let fdt = Fdt::parse(data).map_err(|error| error.to_string())?;
    let cpus = fdt
        .find("/cpus")
        .ok_or_else(|| "DTB has no /cpus node".to_string())?;

    let mut entries = Vec::new();
    for cpu in cpu_nodes(cpus) {
        let reg = match cpu.cells("reg").as_deref() {
            Some([id]) => Some(u64::from(*id)),
            Some([hi, lo]) => Some((u64::from(*hi) << 32) | u64::from(*lo)),
            _ => None,
        };
        let isa = cpu.property("riscv,isa").and_then(|property| {
            property.as_str().map(str::to_string).or_else(|| {
                property
                    .as_strings()
                    .and_then(|values| values.first().copied().map(str::to_string))
            })
        });
        entries.push(CpuIsaEntry { reg, isa });
    }
    Ok(entries)
}

/// CPU children of `/cpus`, using the typed-then-name rule.
fn cpu_nodes(cpus: &Node) -> Vec<&Node> {
    let typed: Vec<&Node> = cpus
        .children
        .iter()
        .filter(|node| node.string("device_type") == Some("cpu"))
        .collect();
    if !typed.is_empty() {
        return typed;
    }
    cpus.children
        .iter()
        .filter(|node| node.name.starts_with("cpu@"))
        .collect()
}

pub fn read_cpu_isa_file(path: &Path) -> Result<Vec<String>, String> {
    let data = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    read_cpu_isa(&data).map_err(|error| format!("{}: {error}", path.display()))
}

/// Count the CPU nodes under `/cpus`.
///
/// A node counts when its `device_type` is `"cpu"`. Trees without that
/// property fall back to children named `cpu@...`; `cpu-map` and other
/// non-CPU children are never counted.
pub fn count_cpu_nodes(fdt: &Fdt) -> usize {
    let Some(cpus) = fdt.find("/cpus") else {
        return 0;
    };
    let typed = cpus
        .children
        .iter()
        .filter(|node| node.string("device_type") == Some("cpu"))
        .count();
    if typed > 0 {
        return typed;
    }
    cpus.children
        .iter()
        .filter(|node| node.name.starts_with("cpu@"))
        .count()
}

pub fn count_cpu_nodes_bytes(data: &[u8]) -> Result<usize, String> {
    let fdt = Fdt::parse(data).map_err(|error| error.to_string())?;
    Ok(count_cpu_nodes(&fdt))
}
