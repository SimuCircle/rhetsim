//! Built-in quick-mode machine providers.
//!
//! RISC-V presets are declarative reference machine configurations embedded
//! in `rhetsim-manifest`; this module only applies quick-mode overrides and
//! hosts the x86 option-to-manifest translation.

use crate::machine_provider::{MachineProvider, MachineRegistry};
use crate::request::{MachineRef, Overrides};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_manifest::layers::load_layered_from_strs;
use rhetsim_manifest::manifest::{BusDesc, IrqConnectionDesc, Manifest, MemTargetDesc, UnitDesc};
use rhetsim_manifest::quick_presets::quick_presets;
use rhetsim_manifest::x86_quick::{X86Overrides, X86QuickRequest, MACHINE_CONFIG_KEY};
use rhetsim_manifest::{
    find_platform, find_quick_platform, quick_platforms, EmbeddedPlatform, EmbeddedQuickPlatform,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;

const VIRTIO_MMIO_FIRST_BASE: u64 = 0x1000_1000;
const VIRTIO_MMIO_SIZE: u64 = 0x1000;
pub use rhetsim_manifest::x86_quick::{DEFAULT_X86_BZIMAGE_MEMORY, DEFAULT_X86_MEMORY};

/// One of the built-in RISC-V quick machines.
#[derive(Clone, Copy)]
pub struct RiscvQuickProvider {
    platform: &'static EmbeddedPlatform,
    quick: &'static EmbeddedQuickPlatform,
}

impl RiscvQuickProvider {
    fn new(quick: &'static EmbeddedQuickPlatform) -> Self {
        let platform = find_platform(quick.platform)
            .expect("quick platform must reference an embedded platform");
        Self { platform, quick }
    }
}

impl MachineProvider for RiscvQuickProvider {
    fn name(&self) -> &'static str {
        self.platform.name
    }

    fn aliases(&self) -> &'static [&'static str] {
        self.quick.aliases
    }

    fn description(&self) -> &'static str {
        self.quick.description
    }

    fn arch(&self) -> Option<&'static str> {
        Some(self.platform.arch)
    }

    fn default_cpu(&self) -> Option<&'static str> {
        Some(self.quick.default_cpu)
    }

    fn build(&self, overrides: &Overrides) -> RhetResult<Manifest> {
        let mut manifest = load_layered_from_strs(
            self.platform.machine,
            self.platform.board,
            self.platform.soc,
            self.platform.profile,
        )?;
        apply_riscv_overrides(&mut manifest, self.platform.name, overrides)
            .map_err(RhetError::InvalidConfig)?;
        Ok(manifest)
    }

    fn boot_dtb(&self) -> Option<&'static [u8]> {
        Some(self.quick.dtb)
    }

    fn prepares_dtb(&self) -> bool {
        true
    }

    fn validate_quick_boot(&self, manifest: &Manifest) -> Result<(), String> {
        if manifest.boot.firmware.is_none() {
            return Err("quick mode requires -bios/-firmware".to_string());
        }
        if manifest.boot.kernel.is_none() {
            return Err("quick mode requires -kernel".to_string());
        }
        Ok(())
    }
}

fn x86_platform() -> &'static EmbeddedPlatform {
    find_platform("x86-kvm").expect("embedded x86-kvm platform")
}

/// x86 KVM quick-mode provider.
pub struct X86QuickProvider;

impl MachineProvider for X86QuickProvider {
    fn name(&self) -> &'static str {
        x86_platform().name
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["x86"]
    }

    fn description(&self) -> &'static str {
        "x86-64 KVM virtual machine (flat payload or Linux bzImage)"
    }

    fn arch(&self) -> Option<&'static str> {
        Some(x86_platform().arch)
    }

    fn build(&self, overrides: &Overrides) -> RhetResult<Manifest> {
        let request = x86_request(overrides)?;
        let bzimage = rhetsim_manifest::x86_quick::payload_is_bzimage(&request)?;
        rhetsim_manifest::x86_quick::build_x86_manifest(&request, bzimage)
            .map_err(RhetError::InvalidConfig)
    }
}

fn x86_request(overrides: &Overrides) -> RhetResult<X86QuickRequest> {
    let value = overrides
        .machine
        .get(MACHINE_CONFIG_KEY)
        .ok_or_else(|| RhetError::InvalidConfig("x86-kvm requires x86 overrides".to_string()))?;
    let x86: X86Overrides = serde_json::from_value(value.clone())
        .map_err(|error| RhetError::InvalidConfig(format!("invalid x86 quick config: {error}")))?;
    Ok(X86QuickRequest {
        x86,
        memory: overrides.memory,
        smp: overrides.smp,
        firmware: overrides.firmware.clone(),
        kernel: overrides.kernel.clone(),
        initrd: overrides.initrd.clone(),
        append: overrides.append.clone(),
        virtio_blk: overrides.virtio_blk.clone(),
    })
}

/// Registry with all built-in quick providers.
pub fn default_registry() -> MachineRegistry {
    let mut registry = MachineRegistry::new();
    for quick in quick_platforms() {
        registry
            .register(Arc::new(RiscvQuickProvider::new(quick)))
            .expect("built-in machine providers must be unique");
    }
    registry
        .register(Arc::new(X86QuickProvider))
        .expect("built-in machine providers must be unique");
    registry
}

fn provider_for(
    machine: &str,
) -> Result<(&'static EmbeddedPlatform, &'static EmbeddedQuickPlatform), String> {
    let quick = find_quick_platform(machine).ok_or_else(|| {
        let names: Vec<&str> = quick_platforms()
            .iter()
            .filter_map(|quick| find_platform(quick.platform))
            .map(|platform| platform.name)
            .collect();
        format!(
            "unknown machine '{machine}' (expected {})",
            names.join(", ")
        )
    })?;
    let platform =
        find_platform(quick.platform).expect("quick platform must reference an embedded platform");
    Ok((platform, quick))
}

/// Default RISC-V quick machine reference used by programmatic defaults.
pub fn default_machine() -> MachineRef {
    MachineRef::new("virt")
}

/// Normalize a user-facing architecture name.
pub fn normalize_arch(arch: &str) -> Result<&'static str, String> {
    rhetsim_manifest::normalize_arch(arch).ok_or_else(|| {
        format!(
            "unknown architecture '{arch}' (supported: {})",
            rhetsim_manifest::supported_arches().join(", ")
        )
    })
}

/// Default built-in machine for an architecture.
pub fn default_machine_for_arch(arch: &str) -> Option<&'static str> {
    match rhetsim_manifest::normalize_arch(arch)? {
        "riscv64" => Some("riscv-virt"),
        "x86_64" => Some("x86-kvm"),
        other => quick_platforms().iter().find_map(|quick| {
            let platform = find_platform(quick.platform)?;
            (platform.arch == other).then_some(platform.name)
        }),
    }
}

/// Architecture served by a quick machine name or alias.
pub fn machine_arch(machine: &str) -> Option<&'static str> {
    if let Ok((platform, _)) = provider_for(machine) {
        Some(platform.arch)
    } else if machine == "x86-kvm" || machine == "x86" {
        Some(x86_platform().arch)
    } else {
        None
    }
}

/// Canonical provider name for a quick machine alias.
pub fn canonical_name(machine: &str) -> Result<&'static str, String> {
    Ok(provider_for(machine)?.0.name)
}

/// Component class validation remains the authority for profile semantics and
/// features; the quick-mode alias table is declarative data in manifest.
fn normalize_cpu_profile(requested: &str) -> Result<String, String> {
    quick_presets().normalize_cpu_profile(requested)
}

/// Default RISC-V quick-mode kernel command line from declarative presets.
pub fn default_bootargs() -> String {
    quick_presets().riscv_default_append().to_string()
}

/// Resolve the CPU profile for a machine, applying the machine default.
pub fn default_cpu_profile(machine: &str, requested: Option<&str>) -> Result<String, String> {
    let (_, quick) = provider_for(machine)?;
    normalize_cpu_profile(requested.unwrap_or(quick.default_cpu))
}

fn config_object(unit: &mut UnitDesc) -> &mut serde_json::Map<String, serde_json::Value> {
    if !unit.config.is_object() {
        unit.config = json!({});
    }
    unit.config.as_object_mut().expect("object config")
}

fn set_boot_path(field: &mut Option<String>, value: Option<&std::path::PathBuf>) {
    if let Some(path) = value {
        *field = Some(path.to_string_lossy().into_owned());
    }
}

fn apply_riscv_overrides(
    manifest: &mut Manifest,
    machine: &str,
    overrides: &Overrides,
) -> Result<(), String> {
    set_boot_path(&mut manifest.boot.firmware, overrides.firmware.as_ref());
    set_boot_path(&mut manifest.boot.kernel, overrides.kernel.as_ref());
    set_boot_path(&mut manifest.boot.initrd, overrides.initrd.as_ref());
    if let Some(append) = &overrides.append {
        manifest.boot.append = Some(append.clone());
    }
    let resolved_cpu = overrides
        .cpu
        .as_deref()
        .map(normalize_cpu_profile)
        .transpose()?;

    let roles = &quick_presets().roles;
    if let Some(memory) = overrides.memory {
        if memory == 0 {
            return Err("memory size must be greater than zero".to_string());
        }
        for unit in manifest.units.iter_mut() {
            if unit.kind != roles.riscv_dram.as_str() {
                continue;
            }
            let config = config_object(unit);
            config.insert("size".to_string(), json!(memory));
            config.remove("size_mb");
            let id = unit.id.clone();
            for bus in manifest.buses.iter_mut() {
                if let BusDesc::Mem { targets, .. } = bus {
                    for target in targets.iter_mut().filter(|target| target.unit == id) {
                        target.size = Some(memory);
                    }
                }
            }
        }
    }

    let cpu_indices: Vec<usize> = manifest
        .units
        .iter()
        .enumerate()
        .filter(|(_, unit)| unit.kind == roles.riscv_cpu.as_str())
        .map(|(index, _)| index)
        .collect();
    if cpu_indices.is_empty() {
        return Err(format!("machine '{machine}' has no CPU unit to configure"));
    }
    let old_cpu_ids: Vec<String> = cpu_indices
        .iter()
        .map(|&index| manifest.units[index].id.clone())
        .collect();
    let existing_count = cpu_indices.len();
    let target_count = overrides.smp.unwrap_or(existing_count);
    if target_count == 0 {
        return Err("SMP hart count must be at least 1".to_string());
    }
    if let Some(resolved) = &resolved_cpu {
        for &index in &cpu_indices {
            let config = config_object(&mut manifest.units[index]);
            config.insert("cpu_type".to_string(), json!(resolved));
        }
    }
    if overrides.smp.is_some() {
        let last_template = manifest.units[*cpu_indices.last().expect("CPU present")].clone();
        let mut new_cpus: Vec<UnitDesc> = cpu_indices
            .iter()
            .take(target_count.min(existing_count))
            .map(|&index| manifest.units[index].clone())
            .collect();
        let mut used_ids: BTreeSet<String> = manifest
            .units
            .iter()
            .filter(|unit| unit.kind != roles.riscv_cpu.as_str())
            .map(|unit| unit.id.clone())
            .collect();
        while new_cpus.len() < target_count {
            let index = new_cpus.len();
            let base = last_template
                .id
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .to_string();
            let mut id = format!("{base}{index}");
            let mut suffix = index;
            while used_ids.contains(&id) {
                suffix += 1;
                id = format!("{base}{suffix}");
            }
            used_ids.insert(id.clone());
            let mut cpu = last_template.clone();
            cpu.id = id;
            if let Some(resolved) = &resolved_cpu {
                let config = config_object(&mut cpu);
                config.insert("cpu_type".to_string(), json!(resolved));
            }
            new_cpus.push(cpu);
        }
        if let Some(sockets) = overrides.sockets {
            if sockets == 0 || !target_count.is_multiple_of(sockets) {
                return Err(format!(
                    "-smp sockets={sockets} must be non-zero and divide {target_count}"
                ));
            }
            let cores_per_socket = target_count / sockets;
            for (index, cpu) in new_cpus.iter_mut().enumerate() {
                let config = config_object(cpu);
                config.insert("socket".to_string(), json!(index / cores_per_socket));
            }
        }
        for index in cpu_indices.iter().rev() {
            manifest.units.remove(*index);
        }
        let new_ids: Vec<String> = new_cpus.iter().map(|unit| unit.id.clone()).collect();
        manifest.units.extend(new_cpus);
        let old_set: BTreeSet<&str> = old_cpu_ids.iter().map(String::as_str).collect();
        for bus in manifest.buses.iter_mut() {
            if let BusDesc::Mem { initiators, .. } = bus {
                initiators.retain(|id| !old_set.contains(id.as_str()));
                for id in &new_ids {
                    if !initiators.contains(id) {
                        initiators.push(id.clone());
                    }
                }
            }
        }
        for unit in manifest.units.iter_mut() {
            if unit.kind == roles.riscv_cpu.as_str() {
                continue;
            }
            if let Some(config) = unit.config.as_object_mut() {
                if config.contains_key("num_harts") {
                    config.insert("num_harts".to_string(), json!(target_count));
                }
                if config.contains_key("num_contexts") {
                    config.insert("num_contexts".to_string(), json!(target_count * 2));
                }
            }
        }
    } else if let Some(sockets) = overrides.sockets {
        if sockets == 0 || !existing_count.is_multiple_of(sockets) {
            return Err(format!(
                "-smp sockets={sockets} must be non-zero and divide {existing_count}"
            ));
        }
        let cores_per_socket = existing_count / sockets;
        for (index, &unit_index) in cpu_indices.iter().enumerate() {
            let config = config_object(&mut manifest.units[unit_index]);
            config.insert("socket".to_string(), json!(index / cores_per_socket));
        }
    }

    add_virtio_blk(manifest, &overrides.virtio_blk)?;
    Ok(())
}

fn add_virtio_blk(manifest: &mut Manifest, disks: &[std::path::PathBuf]) -> Result<(), String> {
    if disks.is_empty() {
        return Ok(());
    }
    let roles = &quick_presets().roles;
    let mut ranges: Vec<(u64, u64)> = manifest
        .buses
        .iter()
        .filter_map(|bus| match bus {
            BusDesc::Mem { targets, .. } => Some(targets),
            _ => None,
        })
        .flatten()
        .map(|target| (target.base, target.size.unwrap_or(VIRTIO_MMIO_SIZE)))
        .collect();
    ranges.sort_by_key(|(base, _)| *base);
    let mut base = VIRTIO_MMIO_FIRST_BASE;
    loop {
        let overlapping = ranges.iter().find(|(start, size)| {
            base < start.saturating_add(*size) && *start < base + VIRTIO_MMIO_SIZE
        });
        let Some((start, size)) = overlapping else {
            break;
        };
        let end = start.saturating_add(*size);
        base = end
            .checked_add(VIRTIO_MMIO_SIZE - 1)
            .map(|value| value & !(VIRTIO_MMIO_SIZE - 1))
            .ok_or_else(|| "virtio-mmio window address overflow".to_string())?;
    }

    let sink = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Irq { connections, .. } => connections.first().map(|conn| conn.to.clone()),
            _ => None,
        })
        .or_else(|| {
            manifest
                .units
                .iter()
                .find(|unit| unit.kind == roles.riscv_intc.as_str())
                .map(|unit| unit.id.clone())
        })
        .ok_or_else(|| "no interrupt controller in machine manifest".to_string())?;
    let mut used_irqs: BTreeSet<u32> = manifest
        .buses
        .iter()
        .filter_map(|bus| match bus {
            BusDesc::Irq { connections, .. } => Some(connections),
            _ => None,
        })
        .flatten()
        .filter_map(|connection| connection.irq)
        .collect();
    let mut next_irq = || {
        let mut irq = 1u32;
        while used_irqs.contains(&irq) {
            irq += 1;
        }
        used_irqs.insert(irq);
        irq
    };

    let mut new_units = Vec::new();
    let mut new_targets = Vec::new();
    let mut new_connections = Vec::new();
    for disk in disks {
        let mut index = 0usize;
        let id = loop {
            let candidate = format!("virtio-blk{index}");
            if !manifest.units.iter().any(|unit| unit.id == candidate)
                && !new_units.iter().any(|unit: &UnitDesc| unit.id == candidate)
            {
                break candidate;
            }
            index += 1;
        };
        new_units.push(unit(
            &id,
            &roles.riscv_virtio_blk_mmio,
            json!({
                "backend": "file",
                "path": disk.to_string_lossy().into_owned(),
            }),
        ));
        new_targets.push(target(&id, base, VIRTIO_MMIO_SIZE));
        new_connections.push(IrqConnectionDesc {
            from: id,
            to: sink.clone(),
            port: Some("irq".to_string()),
            irq: Some(next_irq()),
        });
        base = base
            .checked_add(VIRTIO_MMIO_SIZE)
            .ok_or_else(|| "virtio-mmio window address overflow".to_string())?;
        while ranges.iter().any(|(start, size)| {
            base < start.saturating_add(*size) && *start < base + VIRTIO_MMIO_SIZE
        }) {
            base = base
                .checked_add(VIRTIO_MMIO_SIZE)
                .ok_or_else(|| "virtio-mmio window address overflow".to_string())?;
        }
    }
    manifest.units.extend(new_units);
    let mem_bus = manifest.buses.iter_mut().find_map(|bus| match bus {
        BusDesc::Mem { targets, .. } => Some(targets),
        _ => None,
    });
    match mem_bus {
        Some(targets) => targets.extend(new_targets),
        None => manifest.buses.push(BusDesc::Mem {
            id: "sys-bus".to_string(),
            overlap: false,
            initiators: Vec::new(),
            targets: new_targets,
        }),
    }
    let irq_connections = manifest.buses.iter_mut().find_map(|bus| match bus {
        BusDesc::Irq { connections, .. } => Some(connections),
        _ => None,
    });
    match irq_connections {
        Some(connections) => connections.extend(new_connections),
        None => manifest.buses.push(BusDesc::Irq {
            id: "plic-irq".to_string(),
            connections: new_connections,
        }),
    }
    Ok(())
}

pub fn build_x86_manifest(overrides: &Overrides, bzimage: bool) -> Result<Manifest, String> {
    let request = x86_request(overrides).map_err(|error| error.to_string())?;
    rhetsim_manifest::x86_quick::build_x86_manifest(&request, bzimage)
}

fn unit(id: &str, kind: &str, config: serde_json::Value) -> UnitDesc {
    UnitDesc {
        id: id.to_string(),
        kind: kind.to_string(),
        template: None,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: None,
        config,
        sub_units: Vec::new(),
        count: None,
        execution: None,
        depends_on: Vec::new(),
    }
}

fn target(unit: &str, base: u64, size: u64) -> MemTargetDesc {
    MemTargetDesc {
        unit: unit.to_string(),
        base,
        size: Some(size),
        visible_to: None,
    }
}
