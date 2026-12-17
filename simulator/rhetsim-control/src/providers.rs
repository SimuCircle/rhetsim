//! Built-in quick-mode machine providers.
//!
//! RISC-V presets are the declarative reference machine configurations
//! embedded at compile time. Quick-mode flags only translate to overrides on
//! those manifests; there is no machine-specific execution path.

use crate::provider::{MachineProvider, MachineRegistry};
use crate::request::{MachineRef, Overrides};
use rhetsim_core::backend::BackendKind;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_cpu_profile::{CpuArch, RiscvCpuType};
use rhetsim_manifest::layers::load_layered_from_strs;
use rhetsim_manifest::manifest::{
    BootRoute, BusDesc, IrqConnectionDesc, Manifest, MemTargetDesc, MemoryDesc, UnitDesc,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;

const VIRTIO_MMIO_FIRST_BASE: u64 = 0x1000_1000;
const VIRTIO_MMIO_SIZE: u64 = 0x1000;
const DEFAULT_X86_MEMORY: u64 = 64 * 1024 * 1024;
const DEFAULT_X86_BZIMAGE_MEMORY: u64 = 512 * 1024 * 1024;

/// One of the built-in RISC-V quick machines.
#[derive(Clone, Copy)]
pub struct RiscvQuickProvider {
    name: &'static str,
    aliases: &'static [&'static str],
    default_cpu: &'static str,
    description: &'static str,
    machine: &'static str,
    board: &'static str,
    soc: &'static str,
    profile: Option<&'static str>,
    dtb: &'static [u8],
}

const RISCV_VIRT: RiscvQuickProvider = RiscvQuickProvider {
    name: "riscv-virt",
    aliases: &["virt"],
    default_cpu: "rhetsim-rv64imac",
    description: "RISC-V virt board (OpenSBI + Linux)",
    machine: include_str!("../../../platforms/reference/embedded/riscv-virt/machine.toml"),
    board: include_str!("../../../platforms/reference/embedded/riscv-virt/board.toml"),
    soc: include_str!("../../../platforms/reference/embedded/riscv-virt/soc/riscv-virt.toml"),
    profile: None,

    dtb: include_bytes!("../../../platforms/reference/embedded/riscv-virt/soc/riscv-virt.dtb"),
};

const RISCV_VIRT_ADVANCED: RiscvQuickProvider = RiscvQuickProvider {
    name: "riscv-virt-advanced",
    aliases: &["advanced"],
    default_cpu: "rhetsim-rv64-advanced",
    description: "RISC-V virt board with the advanced CPU profile",
    machine: include_str!("../../../platforms/reference/server/riscv-virt-advanced/machine.toml"),
    board: include_str!("../../../platforms/reference/server/riscv-virt-advanced/board.toml"),
    soc: include_str!(
        "../../../platforms/reference/server/riscv-virt-advanced/soc/riscv-virt-advanced.toml"
    ),
    profile: None,

    dtb: include_bytes!(
        "../../../platforms/reference/server/riscv-virt-advanced/soc/riscv-virt-advanced.dtb"
    ),
};

const CANMV_K230: RiscvQuickProvider = RiscvQuickProvider {
    name: "canmv-k230",
    aliases: &[],
    default_cpu: "thead-c908-full",
    description: "CanMV-K230 embedded board (T-Head C908)",
    machine: include_str!("../../../platforms/reference/embedded/canmv-k230/machine.toml"),
    board: include_str!("../../../platforms/reference/embedded/canmv-k230/board.toml"),
    soc: include_str!("../../../platforms/reference/embedded/canmv-k230/soc/k230.toml"),
    profile: Some(include_str!(
        "../../../platforms/reference/embedded/canmv-k230/profile.toml"
    )),

    dtb: include_bytes!("../../../platforms/reference/embedded/canmv-k230/soc/k230.dtb"),
};

const VISIONFIVE2: RiscvQuickProvider = RiscvQuickProvider {
    name: "visionfive2",
    aliases: &[],
    default_cpu: "sifive-u74",
    description: "VisionFive 2 board (SiFive U74)",
    machine: include_str!("../../../platforms/reference/embedded/visionfive2/machine.toml"),
    board: include_str!("../../../platforms/reference/embedded/visionfive2/board.toml"),
    soc: include_str!("../../../platforms/reference/embedded/visionfive2/soc/u74.toml"),
    profile: None,

    dtb: include_bytes!("../../../platforms/reference/embedded/visionfive2/soc/u74.dtb"),
};

const RISCV_PROVIDERS: &[RiscvQuickProvider] =
    &[RISCV_VIRT, RISCV_VIRT_ADVANCED, CANMV_K230, VISIONFIVE2];

const X86_MACHINE: &str = include_str!("../../../platforms/reference/x86/x86-kvm/machine.toml");
const X86_BOARD: &str = include_str!("../../../platforms/reference/x86/x86-kvm/board.toml");
const X86_SOC: &str = include_str!("../../../platforms/reference/x86/x86-kvm/soc/x86-kvm.toml");

impl MachineProvider for RiscvQuickProvider {
    fn name(&self) -> &'static str {
        self.name
    }

    fn aliases(&self) -> &'static [&'static str] {
        self.aliases
    }

    fn description(&self) -> &'static str {
        self.description
    }

    fn default_cpu(&self) -> Option<&'static str> {
        Some(self.default_cpu)
    }

    fn build(&self, overrides: &Overrides) -> OmniResult<Manifest> {
        let mut manifest =
            load_layered_from_strs(self.machine, self.board, self.soc, self.profile)?;
        apply_riscv_overrides(&mut manifest, self.name, overrides)
            .map_err(OmniError::InvalidConfig)?;
        Ok(manifest)
    }

    fn boot_dtb(&self) -> Option<&'static [u8]> {
        Some(self.dtb)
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

/// x86 KVM quick-mode provider.
pub struct X86QuickProvider;

impl MachineProvider for X86QuickProvider {
    fn name(&self) -> &'static str {
        "x86-kvm"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["x86"]
    }

    fn description(&self) -> &'static str {
        "x86-64 KVM virtual machine (flat payload or Linux bzImage)"
    }

    fn build(&self, overrides: &Overrides) -> OmniResult<Manifest> {
        let bzimage = x86_payload_is_bzimage(overrides)?;
        build_x86_manifest(overrides, bzimage).map_err(OmniError::InvalidConfig)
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

fn x86_payload_is_bzimage(overrides: &Overrides) -> OmniResult<bool> {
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
    for provider in RISCV_PROVIDERS {
        registry
            .register(Arc::new(*provider))
            .expect("built-in machine providers must be unique");
    }
    registry
        .register(Arc::new(X86QuickProvider))
        .expect("built-in machine providers must be unique");
    registry
}

fn provider_for(machine: &str) -> Result<&'static RiscvQuickProvider, String> {
    RISCV_PROVIDERS
        .iter()
        .find(|provider| provider.name == machine || provider.aliases.contains(&machine))
        .ok_or_else(|| {
            format!(
                "unknown machine '{machine}' (expected virt, advanced, canmv-k230 or visionfive2)"
            )
        })
}

/// Default quick machine reference when no `-machine` is given.
pub fn default_machine() -> MachineRef {
    MachineRef::new("virt")
}

/// Canonical provider name for a quick machine alias.
pub fn canonical_name(machine: &str) -> Result<&'static str, String> {
    Ok(provider_for(machine)?.name)
}

fn normalize_cpu_profile(requested: &str) -> Result<String, String> {
    let alias = match requested {
        "rv64imac" | "imac" => "rhetsim-rv64imac",
        "rv64-advanced" | "advanced" => "rhetsim-rv64-advanced",
        "u74" => "sifive-u74",
        "c908" => "thead-c908",
        "c908-full" => "thead-c908-full",
        "c908-v" => "thead-c908-v",
        "k230" => "thead-c908-full",
        other => other,
    };
    let cpu = RiscvCpuType::parse(alias)
        .map_err(|error| format!("unknown CPU profile '{requested}': {error}"))?;
    cpu.ensure_implemented()
        .map_err(|error| format!("CPU profile '{requested}': {error}"))?;
    Ok(cpu.name().to_string())
}

/// Resolve the CPU profile for a machine, applying the machine default.
pub fn default_cpu_profile(machine: &str, requested: Option<&str>) -> Result<String, String> {
    let provider = provider_for(machine)?;
    normalize_cpu_profile(requested.unwrap_or(provider.default_cpu))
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

    if let Some(memory) = overrides.memory {
        if memory == 0 {
            return Err("memory size must be greater than zero".to_string());
        }
        for unit in manifest.units.iter_mut() {
            if unit.kind != "rhetsim-mem-dram" {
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
        .filter(|(_, unit)| CpuArch::from_unit_kind(&unit.kind).is_some())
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
            .filter(|unit| CpuArch::from_unit_kind(&unit.kind).is_none())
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
            if CpuArch::from_unit_kind(&unit.kind).is_some() {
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
                .find(|unit| unit.kind == "rhetsim-intc-plic")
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
            "rhetsim-io-virtio-blk",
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

fn build_x86_manifest(overrides: &Overrides, bzimage: bool) -> Result<Manifest, String> {
    let x86 = overrides
        .x86
        .as_ref()
        .ok_or_else(|| "x86-kvm requires x86 overrides".to_string())?;
    let firmware = x86.firmware.as_ref().or(overrides.firmware.as_ref());
    let payload = x86.payload.as_ref().or(overrides.kernel.as_ref());
    if firmware.is_none() && payload.is_none() {
        return Err("x86-kvm requires -kernel <flat payload|bzImage>".to_string());
    }

    let mut manifest = load_layered_from_strs(X86_MACHINE, X86_BOARD, X86_SOC, None)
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
        let mode = x86.mode.clone().unwrap_or_else(|| "real16".to_string());
        let load_addr = x86.load_addr.unwrap_or(0x1000);
        let entry = x86.entry.unwrap_or(load_addr);
        let stack = x86.stack.unwrap_or(0x8000);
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
        .find(|unit| unit.kind == "rhetsim-x86-kvm-service")
    {
        let config = config_object(service);
        config.insert("irqchip".to_string(), json!(kernel_irqchip));
        config.insert("pit".to_string(), json!(kernel_irqchip));
    }
    let host_id = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-cpu-x86")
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
    let dpu_enabled = x86.riscv_soc
        || x86.riscv_soc_inner_os.is_some()
        || x86.riscv_soc_inner_uart_log.is_some()
        || x86.riscv_soc_inner_uart_input.is_some()
        || x86.riscv_soc_firmware.is_some()
        || x86.riscv_soc_virtio_blk
        || x86.riscv_soc_virtio_inner
        || x86.riscv_soc_iommu
        || x86.riscv_soc_vdpa;
    let dpu_vdpa = x86.riscv_soc_vdpa;
    let dpu_inner = x86.riscv_soc_virtio_inner || dpu_vdpa;
    let dpu_blk = x86.riscv_soc_virtio_blk || dpu_inner;
    let dpu_iommu = x86.riscv_soc_iommu || dpu_vdpa;
    let iommu_id = if x86.virtio_iommu || dpu_iommu {
        Some("virtio-iommu0".to_string())
    } else {
        None
    };
    let mut connections: Vec<IrqConnectionDesc> = Vec::new();
    let mut next_gsi = u32::from(rhetsim_pci::ROOT_PORT_GSI_BASE);
    for (index, path) in disks.iter().enumerate() {
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            format!("virtio-blk{index}"),
            "rhetsim-io-virtio-blk-pci",
            x86_pci_config(
                &host_id,
                None,
                &[("backend", json!("file")), ("path", json!(path_text(path)))],
            ),
        );
    }
    if let Some(iommu_id) = &iommu_id {
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            iommu_id.clone(),
            "rhetsim-io-virtio-iommu-pci",
            x86_pci_config(&host_id, None, &[]),
        );
    }
    let binding_iommu = if x86.virtio_iommu {
        iommu_id.as_deref()
    } else {
        None
    };
    if x86.virtio_console {
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            "virtio-console0".to_string(),
            "rhetsim-io-virtio-console-pci",
            x86_pci_config(&host_id, binding_iommu, &[]),
        );
    }
    if x86.virtio_rng {
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            "virtio-rng0".to_string(),
            "rhetsim-io-virtio-rng-pci",
            x86_pci_config(&host_id, binding_iommu, &[]),
        );
    }
    if x86.virtio_net {
        let backend = x86.net_backend.as_deref().unwrap_or("null");
        add_x86_pci_unit(
            &mut manifest,
            &mut connections,
            &mut next_gsi,
            "virtio-net0".to_string(),
            "rhetsim-io-virtio-net-pci",
            x86_pci_config(&host_id, binding_iommu, &[("backend", json!(backend))]),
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
        manifest.units.push(unit(
            "dpu",
            "rhetsim-accel-dpu",
            x86_pci_config(&host_id, None, &entries),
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

fn x86_pci_config(
    host: &str,
    iommu: Option<&str>,
    extra: &[(&str, serde_json::Value)],
) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    object.insert("host".to_string(), json!(host));
    if let Some(iommu) = iommu {
        object.insert("iommu".to_string(), json!(iommu));
    }
    for (key, value) in extra {
        object.insert((*key).to_string(), value.clone());
    }
    serde_json::Value::Object(object)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{MachineRef, X86Overrides};

    #[test]
    fn aliases_resolve_to_canonical_names() {
        assert_eq!(canonical_name("virt").unwrap(), "riscv-virt");
        assert_eq!(canonical_name("advanced").unwrap(), "riscv-virt-advanced");
        assert_eq!(canonical_name("canmv-k230").unwrap(), "canmv-k230");
        assert!(canonical_name("k230").is_err());
        assert!(canonical_name("missing").is_err());
    }

    #[test]
    fn cpu_defaults_follow_the_machine() {
        assert_eq!(
            default_cpu_profile("virt", None).unwrap(),
            "rhetsim-rv64imac"
        );
        assert_eq!(
            default_cpu_profile("canmv-k230", None).unwrap(),
            "thead-c908-full"
        );
        assert_eq!(
            default_cpu_profile("canmv-k230", Some("c908-v")).unwrap(),
            "thead-c908-v"
        );
        assert_eq!(
            default_cpu_profile("canmv-k230", Some("k230")).unwrap(),
            "thead-c908-full"
        );
    }

    fn provider_manifest(machine: &str, overrides: &Overrides) -> Manifest {
        default_registry()
            .resolve(&MachineRef::new(machine))
            .expect("provider")
            .build(overrides)
            .expect("manifest")
    }

    #[test]
    fn quick_manifest_matches_the_preset_shape() {
        let manifest = provider_manifest("virt", &Overrides::default());
        assert_eq!(manifest.name, "riscv-virt");
        let cpus: Vec<_> = manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .collect();
        assert_eq!(cpus.len(), 2);
        assert_eq!(
            cpus[0].config["cpu_type"].as_str(),
            Some("rhetsim-rv64imac")
        );
        assert_eq!(cpus[0].config["mem_base"].as_u64(), Some(0x8000_0000));
    }

    #[test]
    fn canmv_k230_preset_keeps_asymmetric_reference_config() {
        let manifest = provider_manifest("canmv-k230", &Overrides::default());
        assert_eq!(manifest.name, "canmv-k230");
        let cpus: Vec<_> = manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .collect();
        assert_eq!(cpus.len(), 2);
        assert_eq!(cpus[0].config["cpu_type"].as_str(), Some("thead-c908-full"));
        assert_eq!(cpus[1].config["cpu_type"].as_str(), Some("thead-c908-v"));
        let profile = manifest.profile.as_ref().expect("profile");
        assert_eq!(profile.name, "k230");
    }

    #[test]
    fn overlay_memory_and_smp_are_applied() {
        let overrides = Overrides {
            memory: Some(128 * 1024 * 1024),
            smp: Some(4),
            ..Overrides::default()
        };
        let manifest = provider_manifest("canmv-k230", &overrides);
        assert_eq!(
            manifest
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
                .count(),
            4
        );
        let dram = manifest
            .units
            .iter()
            .find(|unit| unit.id == "dram0")
            .expect("DRAM unit");
        assert_eq!(dram.config["size"].as_u64(), Some(128 * 1024 * 1024));
        let clint = manifest
            .units
            .iter()
            .find(|unit| unit.id == "clint0")
            .expect("CLINT unit");
        assert_eq!(clint.config["num_harts"].as_u64(), Some(4));
        let plic = manifest
            .units
            .iter()
            .find(|unit| unit.id == "plic0")
            .expect("PLIC unit");
        assert_eq!(plic.config["num_contexts"].as_u64(), Some(8));
    }

    #[test]
    fn x86_provider_is_registered() {
        let registry = default_registry();
        let provider = registry.resolve(&MachineRef::new("x86")).unwrap();
        assert_eq!(provider.name(), "x86-kvm");
        assert_eq!(provider.aliases(), &["x86"]);
        assert_eq!(provider.default_cpu(), None);
        assert!(!provider.description().is_empty());
    }

    #[test]
    fn discovery_metadata_is_present_for_every_provider() {
        let registry = default_registry();
        let providers = registry.providers();
        assert_eq!(providers.len(), 5);
        for provider in providers {
            assert!(!provider.name().is_empty());
            assert!(!provider.description().is_empty(), "{}", provider.name());
        }
        let virt = registry.get("virt").expect("virt alias");
        assert_eq!(virt.default_cpu(), Some("rhetsim-rv64imac"));
        assert_eq!(virt.description(), "RISC-V virt board (OpenSBI + Linux)");
    }

    #[test]
    fn x86_manifest_maps_flat_payload() {
        let overrides = Overrides {
            x86: Some(X86Overrides {
                payload: Some("/tmp/hello.bin".into()),
                memory_size: Some(32 * 1024 * 1024),
                vcpus: Some(1),
                mode: Some("protected32".to_string()),
                console: Some(true),
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = build_x86_manifest(&overrides, false).unwrap();
        assert_eq!(manifest.name, "x86-kvm");
        let cpu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-x86")
            .expect("CPU unit");
        for kind in [
            "rhetsim-x86-kvm-service",
            "rhetsim-bus-pci",
            "rhetsim-x86-pm-timer",
            "rhetsim-x86-smi",
            "rhetsim-x86-s5",
            "rhetsim-x86-com1",
            "rhetsim-x86-cmos",
            "rhetsim-x86-reset",
            "rhetsim-x86-fw-cfg",
        ] {
            assert!(
                manifest.units.iter().any(|unit| unit.kind == kind),
                "missing x86 machine unit {kind}"
            );
        }
        assert_eq!(manifest.units.len(), 10);
        assert_eq!(manifest.boot.route, Some(BootRoute::Platform));
        assert_eq!(manifest.boot.kernel.as_deref(), Some("/tmp/hello.bin"));
        assert_eq!(manifest.boot.mode.as_deref(), Some("protected32"));
        assert_eq!(
            manifest.boot.memory.map(|memory| memory.size),
            Some(32 * 1024 * 1024)
        );
        assert_eq!(manifest.boot.console, Some(true));
        assert_eq!(cpu.kind, "rhetsim-cpu-x86");
        assert_eq!(cpu.config["harts"].as_u64(), Some(1));
        assert!(cpu.config.get("payload").is_none());
        assert!(cpu.config.get("memory_size").is_none());
    }

    #[test]
    fn x86_manifest_declares_virtio_units_and_explicit_irq_routes() {
        let overrides = Overrides {
            x86: Some(X86Overrides {
                payload: Some("/tmp/hello.bin".into()),
                virtio_blk: vec!["disk.img".into()],
                virtio_iommu: true,
                virtio_console: true,
                virtio_rng: true,
                virtio_net: true,
                net_backend: Some("user".to_string()),
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = build_x86_manifest(&overrides, false).unwrap();
        let units: Vec<_> = manifest
            .units
            .iter()
            .map(|unit| (unit.id.as_str(), unit.kind.as_str()))
            .collect();
        assert_eq!(
            units,
            vec![
                ("cpu0", "rhetsim-cpu-x86"),
                ("kvm-service0", "rhetsim-x86-kvm-service"),
                ("pci0", "rhetsim-bus-pci"),
                ("pm-timer0", "rhetsim-x86-pm-timer"),
                ("smi0", "rhetsim-x86-smi"),
                ("s5", "rhetsim-x86-s5"),
                ("com1", "rhetsim-x86-com1"),
                ("cmos0", "rhetsim-x86-cmos"),
                ("reset0", "rhetsim-x86-reset"),
                ("fw-cfg0", "rhetsim-x86-fw-cfg"),
                ("virtio-blk0", "rhetsim-io-virtio-blk-pci"),
                ("virtio-iommu0", "rhetsim-io-virtio-iommu-pci"),
                ("virtio-console0", "rhetsim-io-virtio-console-pci"),
                ("virtio-rng0", "rhetsim-io-virtio-rng-pci"),
                ("virtio-net0", "rhetsim-io-virtio-net-pci"),
            ]
        );
        let cpu = manifest
            .units
            .iter()
            .find(|unit| unit.id == "cpu0")
            .expect("CPU unit");
        for key in [
            "virtio_blk",
            "virtio_console",
            "virtio_rng",
            "virtio_net",
            "net_backend",
            "virtio_iommu",
        ] {
            assert!(cpu.config.get(key).is_none(), "unexpected cpu config.{key}");
        }
        let unit = |id: &str| {
            manifest
                .units
                .iter()
                .find(|unit| unit.id == id)
                .unwrap_or_else(|| panic!("unit {id}"))
        };
        assert_eq!(unit("virtio-blk0").config["host"], "cpu0");
        assert_eq!(unit("virtio-blk0").config["backend"], "file");
        assert_eq!(unit("virtio-blk0").config["path"], "disk.img");
        assert_eq!(unit("virtio-iommu0").config["host"], "cpu0");
        for id in ["virtio-console0", "virtio-rng0", "virtio-net0"] {
            assert_eq!(unit(id).config["host"], "cpu0");
            assert_eq!(unit(id).config["iommu"], "virtio-iommu0", "{id}");
        }
        assert_eq!(unit("virtio-net0").config["backend"], "user");
        assert_eq!(unit("kvm-service0").config["irqchip"], false);
        assert_eq!(unit("kvm-service0").config["pit"], false);
        assert_eq!(unit("pci0").config["host"], "cpu0");
        assert_eq!(unit("com1").config["base"], 0x3f8);
        assert_eq!(unit("com1").config["irq"], 4);
        assert_eq!(manifest.buses.len(), 1);
        let BusDesc::Irq { id, connections } = &manifest.buses[0] else {
            panic!("expected an IRQ bus");
        };
        assert_eq!(id, "pci-irq");
        let routes: Vec<_> = connections
            .iter()
            .map(|connection| {
                (
                    connection.from.as_str(),
                    connection.to.as_str(),
                    connection.port.as_deref(),
                    connection.irq,
                )
            })
            .collect();
        assert_eq!(
            routes,
            vec![
                ("virtio-blk0", "cpu0", Some("irq"), Some(16)),
                ("virtio-iommu0", "cpu0", Some("irq"), Some(17)),
                ("virtio-console0", "cpu0", Some("irq"), Some(18)),
                ("virtio-rng0", "cpu0", Some("irq"), Some(19)),
                ("virtio-net0", "cpu0", Some("irq"), Some(20)),
            ]
        );
    }

    #[test]
    fn x86_manifest_defaults_virtio_net_to_null_backend() {
        let overrides = Overrides {
            x86: Some(X86Overrides {
                payload: Some("/tmp/hello.bin".into()),
                virtio_net: true,
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = build_x86_manifest(&overrides, false).unwrap();
        let net = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-io-virtio-net-pci")
            .expect("virtio-net unit");
        assert_eq!(net.config["backend"], "null");
    }

    #[test]
    fn x86_manifest_maps_dpu_endpoint_unit() {
        let overrides = Overrides {
            x86: Some(X86Overrides {
                payload: Some("/tmp/hello.bin".into()),
                virtio_blk: vec!["disk.img".into()],
                riscv_soc: true,
                riscv_soc_inner_os: Some("/tmp/inner".into()),
                riscv_soc_vdpa: true,
                riscv_soc_virtio_blk: true,
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = build_x86_manifest(&overrides, false).unwrap();
        let dpu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-accel-dpu")
            .expect("DPU endpoint unit");
        assert_eq!(dpu.id, "dpu");
        assert_eq!(dpu.config["host"], "cpu0");
        assert_eq!(dpu.config["inner_os"], "/tmp/inner");
        assert_eq!(dpu.config["virtio_inner"], true);
        assert_eq!(dpu.config["virtio_blk"], true);
        assert_eq!(dpu.config["vdpa"], true);
        assert_eq!(dpu.config["iommu"], "virtio-iommu0");
        let iommu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-io-virtio-iommu-pci")
            .expect("virtio-iommu unit");
        assert_eq!(iommu.id, "virtio-iommu0");
        let cpu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-x86")
            .expect("CPU unit");
        assert!(cpu.config.get("riscv_soc").is_none());
        let Some(BusDesc::Irq { connections, .. }) = manifest
            .buses
            .iter()
            .find(|bus| matches!(bus, BusDesc::Irq { .. }))
        else {
            panic!("IRQ bus");
        };
        assert!(connections
            .iter()
            .any(|connection| connection.from == "virtio-iommu0" && connection.irq == Some(17)));
    }

    #[test]
    fn x86_manifest_requires_an_image() {
        let overrides = Overrides {
            x86: Some(X86Overrides::default()),
            ..Overrides::default()
        };
        assert!(build_x86_manifest(&overrides, false).is_err());
    }

    #[test]
    fn x86_manifest_uses_bzimage_defaults_and_ignores_flat_fields() {
        let overrides = Overrides {
            smp: Some(2),
            x86: Some(X86Overrides {
                payload: Some("/tmp/hello.bin".into()),
                mode: Some("long64".to_string()),
                load_addr: Some(0x2000),
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = build_x86_manifest(&overrides, true).unwrap();
        assert_eq!(
            manifest.boot.memory.map(|memory| memory.size),
            Some(DEFAULT_X86_BZIMAGE_MEMORY)
        );
        assert!(manifest.boot.mode.is_none());
        assert!(manifest.boot.load_addr.is_none());
        assert!(manifest.boot.entry.is_none());
        assert!(manifest.boot.stack.is_none());
        let cpu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-x86")
            .expect("CPU unit");
        assert_eq!(cpu.config["harts"].as_u64(), Some(2));
    }

    #[test]
    fn x86_manifest_flat_uses_flat_defaults_and_one_vcpu() {
        let overrides = Overrides {
            smp: Some(4),
            x86: Some(X86Overrides {
                payload: Some("/tmp/hello.bin".into()),
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = build_x86_manifest(&overrides, false).unwrap();
        assert_eq!(
            manifest.boot.memory.map(|memory| memory.size),
            Some(DEFAULT_X86_MEMORY)
        );
        assert_eq!(manifest.boot.mode.as_deref(), Some("real16"));
        assert_eq!(manifest.boot.load_addr, Some(0x1000));
        assert_eq!(manifest.boot.entry, Some(0x1000));
        assert_eq!(manifest.boot.stack, Some(0x8000));
        let cpu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-x86")
            .expect("CPU unit");
        assert_eq!(cpu.config["harts"].as_u64(), Some(1));
    }

    #[test]
    fn x86_provider_classifies_bzimage_payload_and_reports_io_errors() {
        let dir = std::env::temp_dir().join(format!("rhetsim-x86-provider-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let payload = dir.join("bzimage.bin");
        let mut image = vec![0u8; 0x1000];
        image[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
        image[0x202..0x206].copy_from_slice(b"HdrS");
        std::fs::write(&payload, image).expect("write bzImage header");

        let overrides = Overrides {
            x86: Some(X86Overrides {
                payload: Some(payload),
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let manifest = X86QuickProvider.build(&overrides).expect("manifest");
        assert_eq!(
            manifest.boot.memory.map(|memory| memory.size),
            Some(DEFAULT_X86_BZIMAGE_MEMORY)
        );

        let missing = dir.join("missing.bin");
        let overrides = Overrides {
            x86: Some(X86Overrides {
                payload: Some(missing),
                ..X86Overrides::default()
            }),
            ..Overrides::default()
        };
        let error = X86QuickProvider
            .build(&overrides)
            .expect_err("missing payload accepted");
        assert!(matches!(error, OmniError::Io(_)), "{error}");
        assert!(error.to_string().contains("read x86 payload"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn quick_topology_matches_reference_machines() {
        use std::collections::BTreeMap;
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("platforms/reference");
        let cases = [
            ("virt", "embedded/riscv-virt/machine.toml", None),
            ("advanced", "server/riscv-virt-advanced/machine.toml", None),
            ("canmv-k230", "embedded/canmv-k230/machine.toml", None),
            ("visionfive2", "embedded/visionfive2/machine.toml", None),
        ];
        let registry = default_registry();
        for (machine, path, cpu) in cases {
            let overrides = Overrides {
                cpu: cpu.map(str::to_string),
                ..Overrides::default()
            };
            let provider = registry
                .resolve(&MachineRef::new(machine))
                .expect("provider");
            let quick = provider.build(&overrides).expect("quick manifest");
            let reference = rhetsim_manifest::load_from_file(&root.join(path))
                .unwrap_or_else(|error| panic!("{machine}: reference: {error}"));
            let reference_units: BTreeMap<&str, &str> = reference
                .units
                .iter()
                .map(|unit| (unit.id.as_str(), unit.kind.as_str()))
                .collect();
            for unit in &quick.units {
                assert_eq!(
                    reference_units.get(unit.id.as_str()).copied(),
                    Some(unit.kind.as_str()),
                    "{machine}: unit '{}' does not match the reference topology",
                    unit.id
                );
            }
            let quick_cpu = quick
                .units
                .iter()
                .find(|unit| unit.kind == "rhetsim-cpu-riscv")
                .expect("quick CPU");
            let reference_cpu = reference
                .units
                .iter()
                .find(|unit| unit.kind == "rhetsim-cpu-riscv")
                .expect("reference CPU");
            assert_eq!(
                quick_cpu.config["cpu_type"], reference_cpu.config["cpu_type"],
                "{machine}: cpu_type"
            );
            assert_eq!(
                quick_cpu.config["mem_base"], reference_cpu.config["mem_base"],
                "{machine}: mem_base"
            );
            let quick_cpus = quick
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
                .count();
            let reference_cpus = reference
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
                .count();
            assert_eq!(quick_cpus, reference_cpus, "{machine}: CPU count");

            let ranges = |manifest: &Manifest| -> BTreeMap<String, (u64, u64)> {
                manifest
                    .buses
                    .iter()
                    .find_map(|bus| match bus {
                        BusDesc::Mem { targets, .. } => Some(
                            targets
                                .iter()
                                .filter_map(|target| {
                                    target
                                        .size
                                        .map(|size| (target.unit.clone(), (target.base, size)))
                                })
                                .collect(),
                        ),
                        _ => None,
                    })
                    .expect("memory bus")
            };
            let quick_ranges = ranges(&quick);
            let reference_ranges = ranges(&reference);
            for (unit, range) in &quick_ranges {
                assert_eq!(
                    reference_ranges.get(unit),
                    Some(range),
                    "{machine}: memory target '{unit}'"
                );
            }
        }
    }
}
