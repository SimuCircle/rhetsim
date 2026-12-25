//! x86 KVM quick-mode manifest construction from declarative presets.
//!
//! This module keeps x86 quick topology and payload-classification policy in
//! the manifest data layer; the generic control provider only converts its
//! request and forwards it here.

use crate::data::embedded_platforms::find_platform;
use crate::data::quick_presets::quick_presets;
use crate::layers::load_layered_from_strs;
use crate::manifest::{BootRoute, BusDesc, IrqConnectionDesc, Manifest, MemoryDesc, UnitDesc};
use rhetsim_core::backend::BackendKind;
use rhetsim_core::error::RhetResult;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

pub const DEFAULT_X86_MEMORY: u64 = 64 * 1024 * 1024;
pub const DEFAULT_X86_BZIMAGE_MEMORY: u64 = 512 * 1024 * 1024;
/// Machine-config key carrying x86-specific typed overrides.
pub const MACHINE_CONFIG_KEY: &str = "x86";

/// x86 KVM quick-mode options (provider-owned typed configuration).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct X86Overrides {
    /// Flat payload or bzImage.
    pub payload: Option<PathBuf>,
    /// Firmware image (OVMF).
    pub firmware: Option<PathBuf>,
    /// Flat-payload mode (`real16`, `protected32`, `long64`).
    pub mode: Option<String>,
    /// Payload load address.
    pub load_addr: Option<u64>,
    /// Entry address.
    pub entry: Option<u64>,
    /// Stack address.
    pub stack: Option<u64>,
    /// vCPU count.
    pub vcpus: Option<usize>,
    /// Guest memory size in bytes.
    pub memory_size: Option<u64>,
    /// Kernel command line / bzImage cmdline.
    pub cmdline: Option<String>,
    /// bzImage initrd.
    pub initrd: Option<PathBuf>,
    /// PCI virtio-blk images.
    pub virtio_blk: Vec<PathBuf>,
    /// Attach virtio-console.
    pub virtio_console: bool,
    /// Attach virtio-rng.
    pub virtio_rng: bool,
    /// Attach virtio-net.
    pub virtio_net: bool,
    /// Network backend (`user`/`slirp`/`tap`/...).
    pub net_backend: Option<String>,
    /// Mirror COM1 to stdout.
    pub console: Option<bool>,
    /// Build ACPI tables for bzImage boots.
    pub acpi: Option<bool>,
    /// Attach a virtio-iommu.
    pub virtio_iommu: bool,
    /// Enable the inner RISC-V SoC endpoint.
    pub riscv_soc: bool,
    /// Inner SoC OpenSBI/Linux bundle directory.
    pub riscv_soc_inner_os: Option<PathBuf>,
    /// Inner SoC UART log.
    pub riscv_soc_inner_uart_log: Option<PathBuf>,
    /// Inner SoC UART input FIFO.
    pub riscv_soc_inner_uart_input: Option<PathBuf>,
    /// Inner SoC bare-metal firmware.
    pub riscv_soc_firmware: Option<PathBuf>,
    /// Inner SoC virtio-blk function.
    pub riscv_soc_virtio_blk: bool,
    /// Inner SoC virtio-blk through the inner OS.
    pub riscv_soc_virtio_inner: bool,
    /// Inner SoC IOMMU.
    pub riscv_soc_iommu: bool,
    /// Inner SoC vDPA.
    pub riscv_soc_vdpa: bool,
    /// Virtio-net backend for the endpoint's SR-IOV VFs.
    pub riscv_soc_vf_net: Option<String>,
}

/// Provider-normalized x86 quick-mode request shared with the manifest builder.
#[derive(Debug, Clone, Default)]
pub struct X86QuickRequest {
    pub x86: X86Overrides,
    pub memory: Option<u64>,
    pub smp: Option<usize>,
    pub firmware: Option<PathBuf>,
    pub kernel: Option<PathBuf>,
    pub initrd: Option<PathBuf>,
    pub append: Option<String>,
    pub virtio_blk: Vec<PathBuf>,
}

fn x86_platform() -> &'static crate::EmbeddedPlatform {
    find_platform("x86-kvm").expect("embedded x86-kvm platform")
}

/// Whether the x86 payload bytes use the Linux bzImage boot-protocol header.
/// The header signature is declarative data in `quick_presets.toml`; the x86
/// `BootProtocol` remains the authority during asset loading.
pub fn payload_is_bzimage(request: &X86QuickRequest) -> RhetResult<bool> {
    let Some(path) = request.x86.payload.as_deref().or(request.kernel.as_deref()) else {
        return Ok(false);
    };
    let bytes = std::fs::read(path).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("read x86 payload '{}': {error}", path.display()),
        )
    })?;
    Ok(quick_presets()
        .boot_payload
        .as_ref()
        .is_some_and(|payload| payload.matches(&bytes)))
}

fn path_text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn preset_device<'a>(
    presets: &'a crate::quick_presets::QuickPresets,
    key: &str,
) -> Result<&'a crate::quick_presets::QuickDeviceTemplate, String> {
    presets
        .require_device(key)
        .map_err(|error| error.to_string())
}

fn config_object(unit: &mut UnitDesc) -> &mut serde_json::Map<String, serde_json::Value> {
    if !unit.config.is_object() {
        unit.config = json!({});
    }
    unit.config.as_object_mut().expect("object config")
}

pub fn build_x86_manifest(request: &X86QuickRequest, bzimage: bool) -> Result<Manifest, String> {
    let x86 = &request.x86;
    let overrides = request;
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
