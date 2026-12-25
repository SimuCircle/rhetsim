//! Built-in quick-mode machine providers.
//!
//! RISC-V presets are declarative reference machine configurations embedded
//! in `rhetsim-manifest`; this module only applies quick-mode overrides and
//! hosts the x86 option-to-manifest translation.

use crate::machine_provider::{MachineProvider, MachineRegistry};
use crate::request::{MachineRef, Overrides};
use rhetsim_core::backend::BackendKind;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_manifest::layers::load_layered_from_strs;
use rhetsim_manifest::manifest::{
    BootRoute, BusDesc, IrqConnectionDesc, Manifest, MemTargetDesc, MemoryDesc, UnitDesc,
};
use rhetsim_manifest::quick_presets::quick_presets;
use rhetsim_manifest::{
    find_platform, find_quick_platform, quick_platforms, EmbeddedPlatform, EmbeddedQuickPlatform,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;

const VIRTIO_MMIO_FIRST_BASE: u64 = 0x1000_1000;
const VIRTIO_MMIO_SIZE: u64 = 0x1000;
pub const DEFAULT_X86_MEMORY: u64 = 64 * 1024 * 1024;
pub const DEFAULT_X86_BZIMAGE_MEMORY: u64 = 512 * 1024 * 1024;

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
        let bzimage = x86_payload_is_bzimage(overrides)?;
        build_x86_manifest(overrides, bzimage).map_err(RhetError::InvalidConfig)
    }
}

/// Whether the x86 payload bytes use the Linux bzImage boot-protocol header.
/// The x86 BootProtocol remains the authority during asset loading; the
/// provider only needs the classification to choose quick-manifest defaults.
fn is_x86_bzimage(data: &[u8]) -> bool {
    const HEADER_MAGIC_OFFSET: usize = 0x202;
    const BOOT_FLAG_OFFSET: usize = 0x1fe;
    data.len() > HEADER_MAGIC_OFFSET + 4
        && data[BOOT_FLAG_OFFSET..BOOT_FLAG_OFFSET + 2] == [0x55, 0xaa]
        && data[HEADER_MAGIC_OFFSET..HEADER_MAGIC_OFFSET + 4] == *b"HdrS"
}

fn x86_payload_path(overrides: &Overrides) -> Option<&std::path::Path> {
    overrides
        .x86
        .as_ref()
        .and_then(|x86| x86.payload.as_deref())
        .or(overrides.kernel.as_deref())
}

fn x86_payload_is_bzimage(overrides: &Overrides) -> RhetResult<bool> {
    let Some(path) = x86_payload_path(overrides) else {
        return Ok(false);
    };
    let bytes = std::fs::read(path).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("read x86 payload '{}': {error}", path.display()),
        )
    })?;
    Ok(is_x86_bzimage(&bytes))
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

/// Public RISC-V profile names known to the quick presets. Component class
/// validation remains the authority for profile semantics and features.
const RISCV_PROFILE_NAMES: &[&str] = &["virt", "u74", "c908", "c908v"];

fn normalize_cpu_profile(requested: &str) -> Result<String, String> {
    let alias = match requested {
        "rv64imac"
        | "imac"
        | "rv64-advanced"
        | "advanced"
        | "rhetsim-advanced"
        | "rhetsim-rv64imac"
        | "rhetsim-rv64-advanced" => "virt",
        "u74" | "sifive-u74" => "u74",
        "c908" | "thead-c908" | "thead-c908-full" | "c908-full" | "k230" => "c908",
        "c908v" | "c908-v" | "thead-c908-v" | "thead-c908v" => "c908v",
        other => other,
    };
    if RISCV_PROFILE_NAMES.contains(&alias) {
        Ok(alias.to_string())
    } else {
        Err(format!(
            "unknown CPU profile '{requested}': unknown RISC-V CPU type '{alias}' (known: {})",
            RISCV_PROFILE_NAMES.join(", ")
        ))
    }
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

fn path_text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn preset_device<'a>(
    presets: &'a rhetsim_manifest::quick_presets::QuickPresets,
    key: &str,
) -> Result<&'a rhetsim_manifest::quick_presets::QuickDeviceTemplate, String> {
    presets
        .require_device(key)
        .map_err(|error| error.to_string())
}

pub fn build_x86_manifest(overrides: &Overrides, bzimage: bool) -> Result<Manifest, String> {
    let x86 = overrides
        .x86
        .as_ref()
        .ok_or_else(|| "x86-kvm requires x86 overrides".to_string())?;
    let firmware = x86.firmware.as_ref().or(overrides.firmware.as_ref());
    let payload = x86.payload.as_ref().or(overrides.kernel.as_ref());
    if firmware.is_none() && payload.is_none() {
        return Err("x86-kvm requires -kernel <flat payload|bzImage>".to_string());
    }

    let platform = x86_platform();
    let presets = quick_presets();
    let roles = &presets.roles;
    let mut manifest = load_layered_from_strs(
        platform.machine,
        platform.board,
        platform.soc,
        platform.profile,
    )
    .map_err(|error| format!("x86-kvm reference machine: {error}"))?;
    manifest.boot.route = Some(BootRoute::Platform);
    let memory = x86.memory_size.or(overrides.memory).unwrap_or(if bzimage {
        DEFAULT_X86_BZIMAGE_MEMORY
    } else {
        DEFAULT_X86_MEMORY
    });
    if memory == 0 {
        return Err("x86-kvm memory size must be greater than zero".to_string());
    }
    manifest.boot.memory = Some(MemoryDesc {
        base: 0,
        size: memory,
    });
    if let Some(console) = x86.console {
        manifest.boot.console = Some(console);
    }
    if let Some(acpi) = x86.acpi {
        manifest.boot.acpi = Some(acpi);
    }
    if let Some(firmware) = firmware {
        manifest.boot.firmware = Some(path_text(firmware));
    }
    if let Some(payload) = payload {
        manifest.boot.kernel = Some(path_text(payload));
    }
    if !bzimage {
        let flat = &presets.flat_boot;
        let mode = x86.mode.clone().unwrap_or_else(|| flat.mode.clone());
        let load_addr = x86.load_addr.unwrap_or(flat.load_addr);
        let entry = x86.entry.or(flat.entry).unwrap_or(load_addr);
        let stack = x86.stack.unwrap_or(flat.stack);
        manifest.boot.mode = Some(mode);
        manifest.boot.load_addr = Some(load_addr);
        manifest.boot.entry = Some(entry);
        manifest.boot.stack = Some(stack);
    }
    if let Some(cmdline) = x86.cmdline.as_ref().or(overrides.append.as_ref()) {
        manifest.boot.append = Some(cmdline.clone());
    }
    if let Some(initrd) = x86.initrd.as_ref().or(overrides.initrd.as_ref()) {
        manifest.boot.initrd = Some(path_text(initrd));
    }

    if x86.net_backend.is_some() && !x86.virtio_net {
        return Err("x86-kvm: net_backend requires virtio_net".to_string());
    }
    let kernel_irqchip = bzimage || manifest.boot.firmware.is_some();
    if let Some(service) = manifest
        .units
        .iter_mut()
        .find(|unit| unit.kind == roles.x86_service.as_str())
    {
        let config = config_object(service);
        config.insert("irqchip".to_string(), json!(kernel_irqchip));
        config.insert("pit".to_string(), json!(kernel_irqchip));
    }
    let host_id = manifest
        .units
        .iter()
        .find(|unit| unit.kind == roles.x86_cpu.as_str())
        .map(|unit| unit.id.clone())
        .ok_or_else(|| "x86-kvm reference machine has no x86 CPU unit".to_string())?;
    {
        let cpu = manifest
            .units
            .iter_mut()
            .find(|unit| unit.id == host_id)
            .expect("x86 CPU unit was found above");
        cpu.backend = BackendKind::Kvm;
        let config = config_object(cpu);
        let harts = if bzimage {
            x86.vcpus.or(overrides.smp).unwrap_or(1)
        } else {
            x86.vcpus.unwrap_or(1)
        };
        config.insert("harts".to_string(), json!(harts));
    }

    // Peripheral devices are explicit component units wired to the machine
    // core over an IRQ bus. Device order determines PCIe root-port order and
    // therefore the GSI assigned to each function (ROOT_PORT_GSI_BASE + index).
    let disks = if x86.virtio_blk.is_empty() {
        &overrides.virtio_blk
    } else {
        &x86.virtio_blk
    };
    if let Some(value) = x86.riscv_soc_vf_net.as_deref() {
        if rhetsim_virtio_api::NetBackendKind::parse(value).is_none() {
            return Err(format!(
                "x86-kvm: invalid vf_net '{value}' (null, loopback, user/slirp, tap, socket-*)"
            ));
        }
    }
    let dpu_enabled = x86.riscv_soc
        || x86.riscv_soc_inner_os.is_some()
        || x86.riscv_soc_inner_uart_log.is_some()
        || x86.riscv_soc_inner_uart_input.is_some()
        || x86.riscv_soc_firmware.is_some()
        || x86.riscv_soc_virtio_blk
        || x86.riscv_soc_virtio_inner
        || x86.riscv_soc_iommu
        || x86.riscv_soc_vdpa
        || x86.riscv_soc_vf_net.is_some();
    let dpu_vdpa = x86.riscv_soc_vdpa;
    let dpu_inner = x86.riscv_soc_virtio_inner || dpu_vdpa;
    let dpu_blk = x86.riscv_soc_virtio_blk || dpu_inner;
    let dpu_iommu = x86.riscv_soc_iommu || dpu_vdpa;
    let iommu_template = preset_device(presets, "virtio-iommu")?;
    let iommu_id = if x86.virtio_iommu || dpu_iommu {
        Some(iommu_template.id.clone())
    } else {
        None
    };
    let mut connections: Vec<IrqConnectionDesc> = Vec::new();
    let mut next_gsi = u32::from(rhetsim_pci::ROOT_PORT_GSI_BASE);
    let blk_template = preset_device(presets, "virtio-blk")?;
    for (index, path) in disks.iter().enumerate() {
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            format!("{}{index}", blk_template.id),
            &blk_template.kind,
            blk_template.config_with(&host_id, None, &[("path", json!(path_text(path)))]),
        );
    }
    if let Some(iommu_id) = &iommu_id {
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            iommu_id.clone(),
            &iommu_template.kind,
            iommu_template.config_with(&host_id, None, &[]),
        );
    }
    let binding_iommu = if x86.virtio_iommu {
        iommu_id.as_deref()
    } else {
        None
    };
    if x86.virtio_console {
        let template = preset_device(presets, "virtio-console")?;
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            template.id.clone(),
            &template.kind,
            template.config_with(&host_id, binding_iommu, &[]),
        );
    }
    if x86.virtio_rng {
        let template = preset_device(presets, "virtio-rng")?;
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            template.id.clone(),
            &template.kind,
            template.config_with(&host_id, binding_iommu, &[]),
        );
    }
    if x86.virtio_net {
        let backend = x86.net_backend.as_deref().unwrap_or("null");
        let template = preset_device(presets, "virtio-net")?;
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            template.id.clone(),
            &template.kind,
            template.config_with(&host_id, binding_iommu, &[("backend", json!(backend))]),
        );
    }
    if dpu_enabled {
        let mut entries: Vec<(&str, serde_json::Value)> = Vec::new();
        if let Some(path) = &x86.riscv_soc_inner_os {
            entries.push(("inner_os", json!(path_text(path))));
        }
        if let Some(path) = &x86.riscv_soc_inner_uart_log {
            entries.push(("inner_uart_log", json!(path_text(path))));
        }
        if let Some(path) = &x86.riscv_soc_inner_uart_input {
            entries.push(("inner_uart_input", json!(path_text(path))));
        }
        if let Some(path) = &x86.riscv_soc_firmware {
            entries.push(("firmware", json!(path_text(path))));
        }
        if dpu_inner {
            entries.push(("virtio_inner", json!(true)));
        }
        if dpu_blk {
            entries.push(("virtio_blk", json!(true)));
        }
        if dpu_vdpa {
            entries.push(("vdpa", json!(true)));
        }
        if dpu_iommu {
            entries.push(("iommu", json!(iommu_id.clone().unwrap_or_default())));
        }
        if let Some(vf_net) = x86.riscv_soc_vf_net.as_deref() {
            entries.push(("vf_net", json!(vf_net)));
        }
        let template = preset_device(presets, "dpu")?;
        manifest.units.push(unit(
            &template.id,
            &template.kind,
            template.config_with(&host_id, None, &entries),
        ));
    }
    if !connections.is_empty() {
        manifest.buses.push(BusDesc::Irq {
            id: "pci-irq".to_string(),
            connections,
        });
    }
    Ok(manifest)
}

fn add_x86_pci_unit(
    manifest: &mut Manifest,
    connections: &mut Vec<IrqConnectionDesc>,
    next_gsi: &mut u32,
    id: String,
    kind: &str,
    config: serde_json::Value,
) {
    manifest.units.push(unit(&id, kind, config));
    connections.push(IrqConnectionDesc {
        from: id,
        to: "cpu0".to_string(),
        port: Some("irq".to_string()),
        irq: Some(*next_gsi),
    });
    *next_gsi += 1;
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
