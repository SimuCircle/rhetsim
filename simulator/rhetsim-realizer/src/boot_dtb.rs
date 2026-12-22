//! Platform-side device-tree helpers used by boot planning/validation.
//!
//! The generic FDT parser/serializer lives in `rhetsim-fdt`; this module only
//! exposes format-neutral CPU-node counting used by platform boot checks.
//! Architecture-specific CPU properties belong to the CPU component system
//! describers, not the platform.

use rhetsim_fdt::Fdt;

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

/// Parse `data` and count its CPU nodes.
pub fn count_cpu_nodes_bytes(data: &[u8]) -> Result<usize, String> {
    let fdt = Fdt::parse(data).map_err(|error| error.to_string())?;
    Ok(count_cpu_nodes(&fdt))
}
