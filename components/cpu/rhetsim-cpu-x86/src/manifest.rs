//! Manifest-mode x86 KVM machine-core construction.
//!
//! The owning domain's `[boot]` description carries the firmware/payload,
//! memory declaration and boot options; `config` selects CPU sizing and
//! temporarily carries the inline RISC-V endpoint attachment fields.
//! Peripheral devices are independent component units that attach through the
//! generic host interfaces during `Unit::realize`; the machine core defers
//! boot loading to its own `realize` pass so all device units attach first.

use crate::bzimage::{BzImage, BzImageOptions};
use crate::config::X86CpuConfig;
use crate::{CpuMode, InnerOsBundle, KvmCpu};
use crate::{DEBUG_EXIT_PORT, DEFAULT_BZIMAGE_CMDLINE};
use rhetsim_component::ComponentBuildCtx;
use rhetsim_core::backend::execution::{BackendKind, ExecutionBackend};
use rhetsim_core::boot::BootDesc;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::function_reset::{FunctionResetLookup, FunctionResetSink};
use rhetsim_core::irq::IrqSink;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

/// The fields of a manifest unit that x86 construction needs.
struct UnitSpec<'a> {
    id: String,
    config: &'a serde_json::Value,
    backend: BackendKind,
    harts: usize,
    boot: &'a BootDesc,
}

/// Whether one domain boot description boots Linux (a firmware image or a
/// bzImage).
///
/// The CLI uses this to pick scheduler defaults suitable for a Linux boot
/// (a bzImage needs seconds of guest time, not the flat-payload defaults).
pub fn boot_boots_linux(boot: &BootDesc, manifest_dir: &Path) -> bool {
    if boot
        .firmware
        .as_deref()
        .is_some_and(|path| !path.is_empty())
    {
        return true;
    }
    let Some(path) = boot.kernel.as_deref().filter(|path| !path.is_empty()) else {
        return false;
    };
    let mut header = [0u8; 0x210];
    std::fs::File::open(resolve(manifest_dir, path))
        .and_then(|mut file| file.read_exact(&mut header))
        .map(|()| BzImage::is_bzimage(&header))
        .unwrap_or(false)
}

fn boot_memory(desc: &UnitSpec<'_>) -> Result<usize, String> {
    let memory = desc.boot.memory.ok_or_else(|| {
        format!(
            "x86 CPU '{}': domain boot must declare boot.memory = {{ size = ... }}",
            desc.id
        )
    })?;
    if memory.base != 0 {
        return Err(format!(
            "x86 CPU '{}': domain boot memory must start at 0, got {:#x}",
            desc.id, memory.base
        ));
    }
    if memory.size == 0 {
        return Err(format!(
            "x86 CPU '{}': domain boot memory size must be greater than zero",
            desc.id
        ));
    }
    usize::try_from(memory.size).map_err(|_| {
        format!(
            "x86 CPU '{}': guest memory size {} does not fit host usize",
            desc.id, memory.size
        )
    })
}

/// Build one `rhetsim-cpu-x86` unit from a component build context.
pub fn create(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let config = ctx.config::<X86CpuConfig>()?;
    let boot = ctx.boot.ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "x86 CPU '{}': declaring domain has no boot description",
            ctx.id
        ))
    })?;
    let desc = UnitSpec {
        id: ctx.id.to_string(),
        config: ctx.config,
        backend: ctx.backend,
        harts: config.harts,
        boot,
    };
    create_impl(
        &desc,
        ctx.manifest_dir,
        ctx.mem_bus.clone(),
        ctx.function_reset.clone(),
        ctx.timeline.as_ref(),
    )
    .map_err(OmniError::InvalidConfig)
}

fn create_impl(
    desc: &UnitSpec<'_>,
    manifest_dir: &Path,
    bus: Option<Arc<MemBus>>,
    function_reset: Option<Arc<dyn FunctionResetLookup>>,
    timeline: Option<&TimelineHandle>,
) -> Result<Box<dyn Unit>, String> {
    if desc.backend != BackendKind::Kvm {
        return Err(format!("x86 CPU '{}' requires backend = \"kvm\"", desc.id));
    }
    if !KvmCpu::available() {
        return Err(format!("x86 CPU '{}': /dev/kvm is not available", desc.id));
    }
    if let Some(path) = desc
        .boot
        .firmware
        .as_deref()
        .filter(|path| !path.is_empty())
    {
        return build_firmware_unit(desc, manifest_dir, bus, path, function_reset, timeline);
    }
    let image_path = desc
        .boot
        .kernel
        .as_deref()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            format!(
                "x86 CPU '{}': domain boot requires boot.kernel (flat image or bzImage) or boot.firmware",
                desc.id
            )
        })?;
    let image_path = resolve(manifest_dir, image_path);
    let image = std::fs::read(&image_path)
        .map_err(|error| format!("read x86 payload '{}': {error}", image_path.display()))?;

    if BzImage::is_bzimage(&image) {
        build_bzimage_unit(desc, manifest_dir, bus, &image, function_reset, timeline)
    } else {
        build_flat_unit(desc, manifest_dir, bus, &image, timeline)
    }
}

/// RISC-V SoC endpoint options shared by bzImage and firmware boots.
#[derive(Default)]
struct RiscvSocOptions {
    enabled: bool,
    virtio_inner: bool,
    virtio_blk: bool,
    iommu: bool,
    inner_os: Option<String>,
    inner_uart_log: Option<String>,
    inner_uart_input: Option<String>,
    firmware: Option<String>,
    vf_net: Option<crate::NetBackendKind>,
    flr_boundary: Option<String>,
}

fn parse_riscv_soc(desc: &UnitSpec<'_>) -> Result<RiscvSocOptions, String> {
    let enabled = config_bool(desc.config, &["riscv_soc"]).unwrap_or(false);
    let vdpa = config_bool(desc.config, &["riscv_soc_vdpa"]).unwrap_or(false);
    let virtio_inner =
        config_bool(desc.config, &["riscv_soc_virtio_inner"]).unwrap_or(false) || vdpa;
    let virtio_blk =
        config_bool(desc.config, &["riscv_soc_virtio_blk"]).unwrap_or(false) || virtio_inner;
    let iommu = config_bool(desc.config, &["riscv_soc_iommu"]).unwrap_or(false) || vdpa;
    let inner_os = config_str(desc.config, &["riscv_soc_inner_os"]).map(str::to_string);
    let inner_uart_log = config_str(desc.config, &["riscv_soc_inner_uart_log"]).map(str::to_string);
    let inner_uart_input =
        config_str(desc.config, &["riscv_soc_inner_uart_input"]).map(str::to_string);
    let firmware = config_str(desc.config, &["riscv_soc_firmware"]).map(str::to_string);
    let flr_boundary = config_str(desc.config, &["riscv_soc_flr_boundary"]).map(str::to_string);
    let vf_net = config_str(desc.config, &["riscv_soc_vf_net"])
        .map(|value| {
            crate::NetBackendKind::parse(value).ok_or_else(|| {
                format!(
                    "x86 CPU '{}': invalid riscv_soc_vf_net '{value}' (null, loopback, user/slirp, tap, socket-*)",
                    desc.id
                )
            })
        })
        .transpose()?;
    if !enabled
        && (inner_os.is_some()
            || inner_uart_log.is_some()
            || firmware.is_some()
            || virtio_blk
            || virtio_inner
            || iommu
            || vdpa
            || vf_net.is_some()
            || flr_boundary.is_some())
    {
        return Err(format!(
            "x86 CPU '{}': riscv_soc_inner_os/riscv_soc_inner_uart_log/riscv_soc_firmware/riscv_soc_virtio_blk/riscv_soc_virtio_inner/riscv_soc_iommu/riscv_soc_vdpa/riscv_soc_vf_net/riscv_soc_flr_boundary require riscv_soc = true",
            desc.id
        ));
    }
    if virtio_inner && inner_os.is_none() {
        return Err(format!(
            "x86 CPU '{}': riscv_soc_virtio_inner requires riscv_soc_inner_os",
            desc.id
        ));
    }
    if vdpa && inner_os.is_none() {
        return Err(format!(
            "x86 CPU '{}': riscv_soc_vdpa requires riscv_soc_inner_os",
            desc.id
        ));
    }
    if inner_uart_input.is_some() && inner_os.is_none() {
        return Err(format!(
            "x86 CPU '{}': riscv_soc_inner_uart_input requires riscv_soc_inner_os",
            desc.id
        ));
    }
    if inner_uart_log.is_some() && inner_os.is_none() {
        return Err(format!(
            "x86 CPU '{}': riscv_soc_inner_uart_log requires riscv_soc_inner_os",
            desc.id
        ));
    }
    if iommu && !virtio_blk {
        return Err(format!(
            "x86 CPU '{}': riscv_soc_iommu requires riscv_soc_virtio_blk or riscv_soc_virtio_inner",
            desc.id
        ));
    }
    Ok(RiscvSocOptions {
        enabled,
        virtio_inner,
        virtio_blk,
        iommu,
        inner_os,
        inner_uart_log,
        inner_uart_input,
        firmware,
        vf_net,
        flr_boundary,
    })
}

fn resolve_flr_sink(
    desc: &UnitSpec<'_>,
    options: &RiscvSocOptions,
    function_reset: Option<&Arc<dyn FunctionResetLookup>>,
) -> Result<Option<Arc<dyn FunctionResetSink>>, String> {
    let Some(id) = options.flr_boundary.as_deref() else {
        return Ok(None);
    };
    let lookup = function_reset.ok_or_else(|| {
        format!(
            "x86 CPU '{}': riscv_soc_flr_boundary '{id}' requires platform function-reset routing",
            desc.id
        )
    })?;
    lookup.function_reset(id).map(Some).ok_or_else(|| {
        format!(
            "x86 CPU '{}': riscv_soc_flr_boundary '{id}' is not a pcie_function boundary",
            desc.id
        )
    })
}

fn attach_riscv_soc(
    cpu: &mut KvmCpu,
    id: &str,
    manifest_dir: &Path,
    options: &RiscvSocOptions,
) -> Result<(), String> {
    if !options.enabled {
        return Ok(());
    }
    cpu.set_riscv_soc_vf_net(options.vf_net.clone());
    if let Some(path) = &options.inner_uart_input {
        cpu.set_riscv_inner_uart_input(Some(resolve(manifest_dir, path)));
    }
    let firmware_path = options
        .firmware
        .as_deref()
        .map(|path| resolve(manifest_dir, path))
        .or_else(|| std::env::var_os("RHETSIM_RISCV_SOC_FIRMWARE").map(PathBuf::from));
    if let Some(path) = firmware_path {
        let data = std::fs::read(&path).map_err(|error| {
            format!(
                "x86 CPU '{id}': read RISC-V SoC firmware '{}': {error}",
                path.display()
            )
        })?;
        cpu.set_riscv_soc_firmware(Some(Arc::new(data)));
    }
    if let Some(dir) = &options.inner_os {
        let dir = resolve(manifest_dir, dir);
        let bundle = Arc::new(InnerOsBundle::load(&dir).map_err(|error| {
            format!(
                "x86 CPU '{id}': inner OS bundle '{}': {error}",
                dir.display()
            )
        })?);
        let uart_log = options
            .inner_uart_log
            .as_deref()
            .map(|path| resolve(manifest_dir, path));
        if options.virtio_inner {
            cpu.add_riscv_soc_with_inner_os_and_virtio_inner(bundle, uart_log)
                .map_err(|error| format!("x86 CPU '{id}': {error}"))?;
        } else if options.virtio_blk {
            cpu.add_riscv_soc_with_inner_os_and_virtio_blk(bundle, uart_log)
                .map_err(|error| format!("x86 CPU '{id}': {error}"))?;
        } else {
            cpu.add_riscv_soc_with_inner_os(bundle, uart_log)
                .map_err(|error| format!("x86 CPU '{id}': {error}"))?;
        }
    } else if options.virtio_blk {
        cpu.add_riscv_soc_with_virtio_blk()
            .map_err(|error| format!("x86 CPU '{id}': {error}"))?;
    } else {
        cpu.add_riscv_soc()
            .map_err(|error| format!("x86 CPU '{id}': {error}"))?;
    }
    Ok(())
}

/// Deferred boot loading performed after peripheral units have realized.
enum X86BootPlan {
    Firmware {
        image: Vec<u8>,
    },
    BzImage {
        image: Vec<u8>,
        cmdline: String,
        initrd: Option<Vec<u8>>,
        acpi: bool,
    },
    Flat {
        image: Vec<u8>,
        load_addr: u64,
        entry: u64,
        stack: u64,
    },
}

/// Machine-core wrapper that defers boot finalization until all device units
/// in the domain have completed `realize`.
struct X86MachineUnit {
    id: UnitId,
    cpu: KvmCpu,
    boot: Option<X86BootPlan>,
    vcpus: usize,
    memory: usize,
    console: bool,
    spawn_serial_if_unclaimed: bool,
    riscv_soc: RiscvSocOptions,
    manifest_dir: PathBuf,
}

fn unit_error(id: &str, error: impl std::fmt::Display) -> OmniError {
    OmniError::InvalidConfig(format!("x86 CPU '{id}': {error}"))
}

impl X86MachineUnit {
    fn finalize(&mut self) -> OmniResult<()> {
        let id = self.id.as_str().to_string();
        let plan = self.boot.take().ok_or_else(|| {
            OmniError::Internal(format!(
                "x86 CPU '{}': machine core realized twice",
                self.id.as_str()
            ))
        })?;
        let cpu = &mut self.cpu;
        let host_viot_iommu_bdf = cpu.viot_iommu_bdf();

        match plan {
            X86BootPlan::Firmware { image } => {
                let vcpus = self.vcpus;
                cpu.load_firmware(&image)
                    .map_err(|error| unit_error(&id, error))?;
                let inline_iommu = if self.riscv_soc.iommu {
                    if host_viot_iommu_bdf.is_some() {
                        return Err(unit_error(
                            &id,
                            "riscv_soc_iommu and a virtio-iommu device are mutually exclusive",
                        ));
                    }
                    Some(
                        cpu.add_virtio_iommu()
                            .map_err(|error| unit_error(&id, format!("virtio-iommu: {error}")))?,
                    )
                } else {
                    None
                };
                cpu.enable_fw_cfg(vcpus, inline_iommu.or(host_viot_iommu_bdf))
                    .map_err(|error| unit_error(&id, error))?;
                attach_riscv_soc(cpu, &id, &self.manifest_dir, &self.riscv_soc)
                    .map_err(|error| unit_error(&id, error))?;
                info!(
                    target: "x86-kvm",
                    "firmware '{}': {} vCPU(s), {} MiB, reset vector, image {} bytes",
                    id,
                    vcpus,
                    self.memory / (1024 * 1024),
                    image.len()
                );
            }
            X86BootPlan::BzImage {
                image,
                cmdline,
                initrd,
                acpi,
            } => {
                let vcpus = self.vcpus;
                let bzimage = BzImage::parse(&image).map_err(|error| unit_error(&id, error))?;
                let inline_iommu = if self.riscv_soc.iommu {
                    if host_viot_iommu_bdf.is_some() {
                        return Err(unit_error(
                            &id,
                            "riscv_soc_iommu and a virtio-iommu device are mutually exclusive",
                        ));
                    }
                    Some(
                        cpu.add_virtio_iommu()
                            .map_err(|error| unit_error(&id, format!("virtio-iommu: {error}")))?,
                    )
                } else {
                    None
                };
                let viot_iommu_bdf = inline_iommu.or(host_viot_iommu_bdf);
                if viot_iommu_bdf.is_some() && !acpi {
                    return Err(unit_error(&id, "virtio-iommu requires acpi = true"));
                }
                let boot = bzimage
                    .load(
                        cpu,
                        &BzImageOptions {
                            cmdline: &cmdline,
                            initrd: initrd.as_deref(),
                            cpu_count: vcpus,
                            acpi,
                            viot_iommu_bdf,
                        },
                    )
                    .map_err(|error| unit_error(&id, error))?;
                attach_riscv_soc(cpu, &id, &self.manifest_dir, &self.riscv_soc)
                    .map_err(|error| unit_error(&id, error))?;
                info!(
                    target: "x86-kvm",
                    "bzImage '{}': {} vCPU(s), {} MiB, entry {:#x}, acpi={}, initrd={}",
                    id,
                    vcpus,
                    self.memory / (1024 * 1024),
                    boot.entry,
                    acpi,
                    boot.initrd
                        .map(|(addr, size)| format!("{addr:#x}+{size:#x}"))
                        .unwrap_or_else(|| "none".to_string())
                );
            }
            X86BootPlan::Flat {
                image,
                load_addr,
                entry,
                stack,
            } => {
                cpu.load(load_addr, &image)
                    .map_err(|error| unit_error(&id, error))?;
                cpu.set_entry(entry, stack)
                    .map_err(|error| unit_error(&id, error))?;
            }
        }

        cpu.set_console(self.console);
        if self.console && self.spawn_serial_if_unclaimed && !cpu.host_stdin_claimed() {
            cpu.spawn_serial_input();
        }
        Ok(())
    }
}

impl Unit for X86MachineUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-cpu-x86"
    }

    fn caps(&self) -> UnitCaps {
        self.cpu.caps()
    }

    fn shared_handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        self.cpu.shared_handle()
    }

    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        self.cpu.as_irq_sink()
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx<'_>) -> OmniResult<()> {
        self.finalize()
    }

    fn reset(&mut self) -> OmniResult<()> {
        <KvmCpu as Unit>::reset(&mut self.cpu)
    }

    fn reset_requested(&self) -> bool {
        self.cpu.reset_requested()
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        self.cpu.execution_backend()
    }

    fn get_property(&self, key: &str) -> Option<String> {
        self.cpu.get_property(key)
    }

    fn set_property(&mut self, key: &str, value: &str) -> OmniResult<()> {
        self.cpu.set_property(key, value)
    }
}

fn build_bzimage_unit(
    desc: &UnitSpec<'_>,
    manifest_dir: &Path,
    bus: Option<Arc<MemBus>>,
    image: &[u8],
    function_reset: Option<Arc<dyn FunctionResetLookup>>,
    timeline: Option<&TimelineHandle>,
) -> Result<Box<dyn Unit>, String> {
    for (key, present) in [
        ("mode", desc.boot.mode.is_some()),
        ("load_addr", desc.boot.load_addr.is_some()),
        ("entry", desc.boot.entry.is_some()),
        ("stack", desc.boot.stack.is_some()),
    ] {
        if present {
            return Err(format!(
                "x86 CPU '{}': boot.{key} is not applicable to bzImage boot",
                desc.id
            ));
        }
    }

    let vcpus = desc.harts;
    if !(1..=64).contains(&vcpus) {
        return Err(format!(
            "x86 CPU '{}': harts must be between 1 and 64, got {vcpus}",
            desc.id
        ));
    }
    let memory = boot_memory(desc)?;
    let cmdline = desc
        .boot
        .append
        .as_deref()
        .unwrap_or(DEFAULT_BZIMAGE_CMDLINE)
        .to_string();
    let initrd = match desc.boot.initrd.as_deref() {
        Some(path) => {
            let path = resolve(manifest_dir, path);
            let data = std::fs::read(&path)
                .map_err(|error| format!("read x86 initrd '{}': {error}", path.display()))?;
            Some(data)
        }
        None => None,
    };
    let acpi = desc.boot.acpi.unwrap_or(true);
    let riscv_soc = parse_riscv_soc(desc)?;
    let flr_sink = resolve_flr_sink(desc, &riscv_soc, function_reset.as_ref())?;

    let mut cpu = if vcpus > 1 {
        KvmCpu::new_with_irqchip_smp(&desc.id, memory, CpuMode::Protected32, vcpus)
    } else {
        KvmCpu::new_with_irqchip(&desc.id, memory, CpuMode::Protected32)
    }
    .map_err(|error| error.to_string())?;
    attach_timeline(&mut cpu, timeline);
    if let Some(max_exits) = desc.boot.max_exits {
        cpu.set_max_exits(max_exits);
    }
    cpu.set_riscv_soc_flr_sink(flr_sink);
    cpu.set_io_exit_port(DEBUG_EXIT_PORT);
    if let Some(bus) = bus {
        cpu.set_bus(bus);
    }
    let console = desc.boot.console.unwrap_or(true);
    Ok(Box::new(X86MachineUnit {
        id: UnitId::new(desc.id.clone()),
        cpu,
        boot: Some(X86BootPlan::BzImage {
            image: image.to_vec(),
            cmdline,
            initrd,
            acpi,
        }),
        vcpus,
        memory,
        console,
        spawn_serial_if_unclaimed: true,
        riscv_soc,
        manifest_dir: manifest_dir.to_path_buf(),
    }))
}

/// Build a VM that starts at the x86 reset vector with a firmware flash image.
fn build_firmware_unit(
    desc: &UnitSpec<'_>,
    manifest_dir: &Path,
    bus: Option<Arc<MemBus>>,
    path: &str,
    function_reset: Option<Arc<dyn FunctionResetLookup>>,
    timeline: Option<&TimelineHandle>,
) -> Result<Box<dyn Unit>, String> {
    let vcpus = desc.harts;
    if !(1..=64).contains(&vcpus) {
        return Err(format!(
            "x86 CPU '{}': harts must be between 1 and 64, got {vcpus}",
            desc.id
        ));
    }
    let memory = boot_memory(desc)?;
    let path = resolve(manifest_dir, path);
    let firmware = std::fs::read(&path).map_err(|error| {
        format!(
            "x86 CPU '{}': read firmware '{}': {error}",
            desc.id,
            path.display()
        )
    })?;
    let riscv_soc = parse_riscv_soc(desc)?;
    let flr_sink = resolve_flr_sink(desc, &riscv_soc, function_reset.as_ref())?;
    let mut cpu = if vcpus > 1 {
        KvmCpu::new_with_irqchip_smp(&desc.id, memory, CpuMode::Real16, vcpus)
    } else {
        KvmCpu::new_with_irqchip(&desc.id, memory, CpuMode::Real16)
    }
    .map_err(|error| error.to_string())?;
    attach_timeline(&mut cpu, timeline);
    if let Some(max_exits) = desc.boot.max_exits {
        cpu.set_max_exits(max_exits);
    }
    cpu.set_riscv_soc_flr_sink(flr_sink);
    if let Some(bus) = bus {
        cpu.set_bus(bus);
    }
    let console = desc.boot.console.unwrap_or(true);
    Ok(Box::new(X86MachineUnit {
        id: UnitId::new(desc.id.clone()),
        cpu,
        boot: Some(X86BootPlan::Firmware { image: firmware }),
        vcpus,
        memory,
        console,
        spawn_serial_if_unclaimed: true,
        riscv_soc,
        manifest_dir: manifest_dir.to_path_buf(),
    }))
}

fn build_flat_unit(
    desc: &UnitSpec<'_>,
    manifest_dir: &Path,
    bus: Option<Arc<MemBus>>,
    image: &[u8],
    timeline: Option<&TimelineHandle>,
) -> Result<Box<dyn Unit>, String> {
    for (key, present) in [
        ("initrd", desc.boot.initrd.is_some()),
        ("append", desc.boot.append.is_some()),
    ] {
        if present {
            return Err(format!(
                "x86 CPU '{}': boot.{key} is only valid for a bzImage",
                desc.id
            ));
        }
    }
    let vcpus = desc.harts;
    if vcpus != 1 {
        return Err(format!(
            "x86 CPU '{}': harts applies to bzImage boot; flat payloads run one vCPU",
            desc.id
        ));
    }

    let memory_size = boot_memory(desc)?;
    let load_addr = desc.boot.load_addr.unwrap_or(0x1000);
    let entry = desc.boot.entry.unwrap_or(load_addr);
    let stack = desc.boot.stack.unwrap_or(0x8000);
    let mode = match desc.boot.mode.as_deref() {
        None | Some("real16") | Some("real") => CpuMode::Real16,
        Some("protected32") | Some("prot32") | Some("p32") => CpuMode::Protected32,
        Some("long64") | Some("long") | Some("lm64") => CpuMode::Long64,
        Some(other) => {
            return Err(format!(
            "x86 CPU '{}': unknown boot.mode '{other}' (expected real16, protected32 or long64)",
            desc.id
        ))
        }
    };

    let load_end = load_addr
        .checked_add(image.len() as u64)
        .ok_or_else(|| format!("x86 CPU '{}': payload range overflows", desc.id))?;
    match mode {
        CpuMode::Real16 => {
            if load_addr >= 0x1_0000
                || entry >= 0x1_0000
                || stack >= 0x1_0000
                || load_end > 0x1_0000
            {
                return Err(format!(
                    "x86 CPU '{}': real-mode addresses must stay below 0x10000",
                    desc.id
                ));
            }
        }
        CpuMode::Protected32 => {
            if load_addr >= 0x1_0000_0000 || entry >= 0x1_0000_0000 || stack >= 0x1_0000_0000 {
                return Err(format!(
                    "x86 CPU '{}': protected32 addresses must fit in 32 bits",
                    desc.id
                ));
            }
            if load_end > memory_size as u64 {
                return Err(format!(
                    "x86 CPU '{}': payload exceeds guest memory",
                    desc.id
                ));
            }
            if load_addr < crate::GDT_ADDR + crate::GDT_SIZE && load_end > crate::GDT_ADDR {
                return Err(format!(
                    "x86 CPU '{}': payload overlaps the protected-mode GDT at {:#x}",
                    desc.id,
                    crate::GDT_ADDR
                ));
            }
        }
        CpuMode::Long64 => {
            if memory_size as u64 > 1 << 30 {
                return Err(format!(
                    "x86 CPU '{}': long64 identity map supports at most 1 GiB",
                    desc.id
                ));
            }
            let reserved = crate::long_mode_reserved_start(memory_size);
            if load_addr >= reserved || entry >= reserved || stack >= reserved {
                return Err(format!(
                    "x86 CPU '{}': addresses must stay below {reserved:#x}; the top of guest memory holds the long-mode page tables",
                    desc.id
                ));
            }
            if load_end > reserved {
                return Err(format!(
                    "x86 CPU '{}': payload overlaps the long-mode page tables at {reserved:#x}",
                    desc.id
                ));
            }
            if load_addr < crate::GDT_ADDR + crate::GDT_SIZE && load_end > crate::GDT_ADDR {
                return Err(format!(
                    "x86 CPU '{}': payload overlaps the long-mode GDT at {:#x}",
                    desc.id,
                    crate::GDT_ADDR
                ));
            }
        }
    }
    if entry as usize >= memory_size || stack as usize >= memory_size {
        return Err(format!(
            "x86 CPU '{}': entry/stack lie outside guest memory",
            desc.id
        ));
    }

    let mut cpu =
        KvmCpu::new_with_mode(&desc.id, memory_size, mode).map_err(|error| error.to_string())?;
    attach_timeline(&mut cpu, timeline);
    if let Some(max_exits) = desc.boot.max_exits {
        cpu.set_max_exits(max_exits);
    }
    if let Some(bus) = bus {
        cpu.set_bus(bus);
    }
    let console = desc.boot.console.unwrap_or(true);
    Ok(Box::new(X86MachineUnit {
        id: UnitId::new(desc.id.clone()),
        cpu,
        boot: Some(X86BootPlan::Flat {
            image: image.to_vec(),
            load_addr,
            entry,
            stack,
        }),
        vcpus,
        memory: memory_size,
        console,
        spawn_serial_if_unclaimed: false,
        riscv_soc: RiscvSocOptions::default(),
        manifest_dir: manifest_dir.to_path_buf(),
    }))
}

fn attach_timeline(cpu: &mut KvmCpu, timeline: Option<&TimelineHandle>) {
    if let Some(timeline) = timeline {
        cpu.set_timeline(timeline.clone());
    }
}

fn resolve(manifest_dir: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn config_str<'a>(config: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| config.get(*key).and_then(|value| value.as_str()))
}

fn config_bool(config: &serde_json::Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| config.get(*key).and_then(|value| value.as_bool()))
}
