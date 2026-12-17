//! Manifest-mode x86 KVM machine-core construction.
//!
//! The owning domain's `[boot]` description carries the firmware/payload,
//! memory declaration and boot options; `config` only selects CPU sizing.
//! The platform loads every asset once into a [`BootContext`]; this module
//! owns the x86 side: format classification, validation and the deferred
//! boot plan consumed by `Unit::realize`, so all device units attach first.

use crate::bzimage::{BzImage, BzImageOptions};
use crate::config::X86CpuConfig;
use crate::{CpuMode, KvmCpu};
use crate::{DEBUG_EXIT_PORT, DEFAULT_BZIMAGE_CMDLINE};
use rhetsim_component::rhetsim_core::backend::execution::{BackendKind, ExecutionBackend};
use rhetsim_component::rhetsim_core::boot::{BootAssetKind, BootContext};
use rhetsim_component::rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::host::HostMemory;
use rhetsim_component::rhetsim_core::irq::IrqSink;
use rhetsim_component::rhetsim_core::pio::PioHost;
use rhetsim_component::rhetsim_core::service::{
    pio_host_service_key, PioHostService, SharedServices,
};
use rhetsim_component::rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_component::{BootProtocol, ComponentBuildCtx};
use rhetsim_pci::PciHost;
use std::sync::{Arc, Mutex};
use tracing::info;

/// The fields of a manifest unit that x86 construction needs.
struct UnitSpec<'a> {
    id: String,
    backend: BackendKind,
    harts: usize,
    boot: &'a BootContext,
}

/// Whether one loaded boot context boots Linux (a firmware image or a
/// bzImage).
///
/// The x86 component class registers this as its boot classifier; callers
/// use it to pick scheduler defaults suitable for a Linux boot (a bzImage
/// needs seconds of guest time, not the flat-payload defaults).
pub fn boot_boots_linux(ctx: &BootContext) -> bool {
    if ctx.asset(BootAssetKind::Firmware).is_some() {
        return true;
    }
    ctx.asset(BootAssetKind::Kernel)
        .is_some_and(|kernel| BzImage::is_bzimage(&kernel.data))
}

fn boot_memory(desc: &UnitSpec<'_>) -> Result<usize, String> {
    let memory = desc.boot.desc.memory.ok_or_else(|| {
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
        backend: ctx.backend,
        harts: config.harts,
        boot,
    };
    let pci = rhetsim_pci::find_pci_host(&ctx.services, &desc.id)
        .or_else(|| rhetsim_pci::find_any_pci_host(&ctx.services))
        .ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "x86 CPU '{}': machine core requires a rhetsim-bus-pci unit in the domain",
                desc.id
            ))
        })?;
    let service = crate::devices::service_config(&ctx.services, &desc.id).unwrap_or_default();
    let env = MachineEnv {
        pci,
        irqchip: service.irqchip,
        pit: service.pit,
        services: ctx.services.clone(),
    };
    create_impl(&desc, ctx.mem_bus.clone(), &env).map_err(OmniError::InvalidConfig)
}

struct MachineEnv {
    pci: Arc<Mutex<PciHost>>,
    irqchip: bool,
    pit: bool,
    services: SharedServices,
}

fn publish_machine_services(
    services: &SharedServices,
    id: &str,
    cpu: &KvmCpu,
) -> Result<(), String> {
    let host = cpu.host_services();
    services
        .replace_typed(
            format!("kvm.host:{id}"),
            Arc::new(crate::devices::KvmHostService(Arc::clone(&host))),
        )
        .map_err(|error| error.to_string())?;
    let pio: Arc<dyn PioHost> = Arc::clone(&host) as Arc<dyn PioHost>;
    services
        .replace(
            pio_host_service_key(id),
            Arc::new(PioHostService(pio)) as Arc<dyn std::any::Any + Send + Sync>,
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn create_impl(
    desc: &UnitSpec<'_>,
    bus: Option<Arc<MemBus>>,
    env: &MachineEnv,
) -> Result<Box<dyn Unit>, String> {
    if desc.backend != BackendKind::Kvm {
        return Err(format!("x86 CPU '{}' requires backend = \"kvm\"", desc.id));
    }
    if !KvmCpu::available() {
        return Err(format!("x86 CPU '{}': /dev/kvm is not available", desc.id));
    }
    if desc.boot.asset(BootAssetKind::Firmware).is_some() {
        return build_firmware_unit(desc, bus, env);
    }
    let Some(kernel) = desc.boot.asset(BootAssetKind::Kernel) else {
        return Err(format!(
            "x86 CPU '{}': domain boot requires boot.kernel (flat image or bzImage) or boot.firmware",
            desc.id
        ));
    };
    if BzImage::is_bzimage(&kernel.data) {
        build_bzimage_unit(desc, bus, env)
    } else {
        build_flat_unit(desc, bus, env)
    }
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
        let viot_iommu_bdf = cpu.viot_iommu_bdf();

        match plan {
            X86BootPlan::Firmware { image } => {
                let vcpus = self.vcpus;
                cpu.load_firmware(&image)
                    .map_err(|error| unit_error(&id, error))?;
                cpu.enable_fw_cfg(vcpus, viot_iommu_bdf)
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
                if viot_iommu_bdf.is_some() && !acpi {
                    return Err(unit_error(&id, "virtio-iommu requires acpi = true"));
                }
                let vcpus = self.vcpus;
                let bzimage = BzImage::parse(&image).map_err(|error| unit_error(&id, error))?;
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

    fn host_memory(&self) -> Option<Arc<dyn HostMemory>> {
        Some(self.cpu.host_memory())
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

    fn as_boot_protocol(&mut self) -> Option<&mut dyn BootProtocol> {
        Some(self)
    }
}

impl BootProtocol for X86MachineUnit {
    fn prepare_boot(&mut self, ctx: &BootContext) -> OmniResult<()> {
        if let Some(firmware) = ctx.asset(BootAssetKind::Firmware) {
            self.boot = Some(X86BootPlan::Firmware {
                image: firmware.data.clone(),
            });
            return Ok(());
        }
        let Some(kernel) = ctx.asset(BootAssetKind::Kernel) else {
            return Err(OmniError::InvalidConfig(
                "x86 boot requires a firmware or kernel asset".to_string(),
            ));
        };
        if BzImage::is_bzimage(&kernel.data) {
            self.prepare_bzimage(ctx)
        } else {
            self.prepare_flat(ctx, &kernel.data)
        }
    }
}

impl X86MachineUnit {
    /// bzImage validation and plan creation from the loaded boot context.
    fn prepare_bzimage(&mut self, ctx: &BootContext) -> OmniResult<()> {
        let kernel = ctx
            .asset(BootAssetKind::Kernel)
            .expect("kernel asset was classified above");
        for (key, present) in [
            ("mode", ctx.desc.mode.is_some()),
            ("load_addr", ctx.desc.load_addr.is_some()),
            ("entry", ctx.desc.entry.is_some()),
            ("stack", ctx.desc.stack.is_some()),
        ] {
            if present {
                return Err(OmniError::InvalidConfig(format!(
                    "x86 CPU '{}': boot.{key} is not applicable to bzImage boot",
                    self.id.as_str()
                )));
            }
        }
        let cmdline = ctx
            .desc
            .append
            .as_deref()
            .unwrap_or(DEFAULT_BZIMAGE_CMDLINE)
            .to_string();
        let initrd = ctx
            .asset(BootAssetKind::Initrd)
            .map(|asset| asset.data.clone());
        let acpi = ctx.desc.acpi.unwrap_or(true);
        self.boot = Some(X86BootPlan::BzImage {
            image: kernel.data.clone(),
            cmdline,
            initrd,
            acpi,
        });
        Ok(())
    }

    /// Flat-payload validation and plan creation from the loaded boot context.
    fn prepare_flat(&mut self, ctx: &BootContext, image: &[u8]) -> OmniResult<()> {
        for (key, present) in [
            ("initrd", ctx.desc.initrd.is_some()),
            ("append", ctx.desc.append.is_some()),
        ] {
            if present {
                return Err(OmniError::InvalidConfig(format!(
                    "x86 CPU '{}': boot.{key} is only valid for a bzImage",
                    self.id.as_str()
                )));
            }
        }
        let load_addr = ctx.desc.load_addr.unwrap_or(0x1000);
        let entry = ctx.desc.entry.unwrap_or(load_addr);
        let stack = ctx.desc.stack.unwrap_or(0x8000);
        let mode = match ctx.desc.mode.as_deref() {
            None | Some("real16") | Some("real") => CpuMode::Real16,
            Some("protected32") | Some("prot32") | Some("p32") => CpuMode::Protected32,
            Some("long64") | Some("long") | Some("lm64") => CpuMode::Long64,
            Some(other) => {
                return Err(OmniError::InvalidConfig(format!(
                    "x86 CPU '{}': unknown boot.mode '{other}' (expected real16, protected32 or long64)",
                    self.id.as_str()
                )));
            }
        };
        let memory_size = self.memory;
        let load_end = load_addr.checked_add(image.len() as u64).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "x86 CPU '{}': payload range overflows",
                self.id.as_str()
            ))
        })?;
        match mode {
            CpuMode::Real16 => {
                if load_addr >= 0x1_0000
                    || entry >= 0x1_0000
                    || stack >= 0x1_0000
                    || load_end > 0x1_0000
                {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': real-mode addresses must stay below 0x10000",
                        self.id.as_str()
                    )));
                }
            }
            CpuMode::Protected32 => {
                if load_addr >= 0x1_0000_0000 || entry >= 0x1_0000_0000 || stack >= 0x1_0000_0000 {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': protected32 addresses must fit in 32 bits",
                        self.id.as_str()
                    )));
                }
                if load_end > memory_size as u64 {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': payload exceeds guest memory",
                        self.id.as_str()
                    )));
                }
                if load_addr < crate::GDT_ADDR + crate::GDT_SIZE && load_end > crate::GDT_ADDR {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': payload overlaps the protected-mode GDT at {:#x}",
                        self.id.as_str(),
                        crate::GDT_ADDR
                    )));
                }
            }
            CpuMode::Long64 => {
                if memory_size as u64 > 1 << 30 {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': long64 identity map supports at most 1 GiB",
                        self.id.as_str()
                    )));
                }
                let reserved = crate::long_mode_reserved_start(memory_size);
                if load_addr >= reserved || entry >= reserved || stack >= reserved {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': addresses must stay below {reserved:#x}; the top of guest memory holds the long-mode page tables",
                        self.id.as_str()
                    )));
                }
                if load_end > reserved {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': payload overlaps the long-mode page tables at {reserved:#x}",
                        self.id.as_str()
                    )));
                }
                if load_addr < crate::GDT_ADDR + crate::GDT_SIZE && load_end > crate::GDT_ADDR {
                    return Err(OmniError::InvalidConfig(format!(
                        "x86 CPU '{}': payload overlaps the long-mode GDT at {:#x}",
                        self.id.as_str(),
                        crate::GDT_ADDR
                    )));
                }
            }
        }
        if entry as usize >= memory_size || stack as usize >= memory_size {
            return Err(OmniError::InvalidConfig(format!(
                "x86 CPU '{}': entry/stack lie outside guest memory",
                self.id.as_str()
            )));
        }
        self.boot = Some(X86BootPlan::Flat {
            image: image.to_vec(),
            load_addr,
            entry,
            stack,
        });
        Ok(())
    }
}

/// Construct the KVM machine core for a bzImage boot; the boot plan is filled
/// by the boot protocol before realization.
fn build_bzimage_unit(
    desc: &UnitSpec<'_>,
    bus: Option<Arc<MemBus>>,
    env: &MachineEnv,
) -> Result<Box<dyn Unit>, String> {
    let vcpus = desc.harts;
    if !(1..=64).contains(&vcpus) {
        return Err(format!(
            "x86 CPU '{}': harts must be between 1 and 64, got {vcpus}",
            desc.id
        ));
    }
    let memory = boot_memory(desc)?;

    let mut cpu = KvmCpu::new_machine(
        &desc.id,
        memory,
        CpuMode::Protected32,
        vcpus,
        Arc::clone(&env.pci),
        env.irqchip,
        env.pit,
    )
    .map_err(|error| error.to_string())?;
    publish_machine_services(&env.services, &desc.id, &cpu)?;
    if let Some(max_exits) = desc.boot.desc.max_exits {
        cpu.set_max_exits(max_exits);
    }
    cpu.set_io_exit_port(DEBUG_EXIT_PORT);
    if let Some(bus) = bus {
        cpu.set_bus(bus);
    }
    let console = desc.boot.desc.console.unwrap_or(true);
    let unit = X86MachineUnit {
        id: UnitId::new(desc.id.clone()),
        cpu,
        boot: None,
        vcpus,
        memory,
        console,
        spawn_serial_if_unclaimed: true,
    };
    Ok(Box::new(unit))
}

/// Construct the KVM machine core that starts at the x86 reset vector with a
/// firmware flash image; the boot plan is filled by the boot protocol.
fn build_firmware_unit(
    desc: &UnitSpec<'_>,
    bus: Option<Arc<MemBus>>,
    env: &MachineEnv,
) -> Result<Box<dyn Unit>, String> {
    let vcpus = desc.harts;
    if !(1..=64).contains(&vcpus) {
        return Err(format!(
            "x86 CPU '{}': harts must be between 1 and 64, got {vcpus}",
            desc.id
        ));
    }
    let memory = boot_memory(desc)?;
    let mut cpu = KvmCpu::new_machine(
        &desc.id,
        memory,
        CpuMode::Real16,
        vcpus,
        Arc::clone(&env.pci),
        env.irqchip,
        env.pit,
    )
    .map_err(|error| error.to_string())?;
    publish_machine_services(&env.services, &desc.id, &cpu)?;
    if let Some(max_exits) = desc.boot.desc.max_exits {
        cpu.set_max_exits(max_exits);
    }
    if let Some(bus) = bus {
        cpu.set_bus(bus);
    }
    let console = desc.boot.desc.console.unwrap_or(true);
    let unit = X86MachineUnit {
        id: UnitId::new(desc.id.clone()),
        cpu,
        boot: None,
        vcpus,
        memory,
        console,
        spawn_serial_if_unclaimed: true,
    };
    Ok(Box::new(unit))
}

/// Construct the KVM machine core for a flat payload; the boot plan is filled
/// by the boot protocol before realization.
fn build_flat_unit(
    desc: &UnitSpec<'_>,
    bus: Option<Arc<MemBus>>,
    env: &MachineEnv,
) -> Result<Box<dyn Unit>, String> {
    let vcpus = desc.harts;
    if vcpus != 1 {
        return Err(format!(
            "x86 CPU '{}': harts applies to bzImage boot; flat payloads run one vCPU",
            desc.id
        ));
    }
    let memory_size = boot_memory(desc)?;
    let mode = match desc.boot.desc.mode.as_deref() {
        None | Some("real16") | Some("real") => CpuMode::Real16,
        Some("protected32") | Some("prot32") | Some("p32") => CpuMode::Protected32,
        Some("long64") | Some("long") | Some("lm64") => CpuMode::Long64,
        Some(other) => {
            return Err(format!(
                "x86 CPU '{}': unknown boot.mode '{other}' (expected real16, protected32 or long64)",
                desc.id
            ));
        }
    };

    // Flat payloads rely on architectural HLT exits to stop; the in-kernel
    // irqchip would park a halted vCPU indefinitely instead of returning.
    let mut cpu = KvmCpu::new_machine(
        &desc.id,
        memory_size,
        mode,
        1,
        Arc::clone(&env.pci),
        false,
        false,
    )
    .map_err(|error| error.to_string())?;
    publish_machine_services(&env.services, &desc.id, &cpu)?;
    if let Some(max_exits) = desc.boot.desc.max_exits {
        cpu.set_max_exits(max_exits);
    }
    if let Some(bus) = bus {
        cpu.set_bus(bus);
    }
    let console = desc.boot.desc.console.unwrap_or(true);
    let unit = X86MachineUnit {
        id: UnitId::new(desc.id.clone()),
        cpu,
        boot: None,
        vcpus,
        memory: memory_size,
        console,
        spawn_serial_if_unclaimed: false,
    };
    Ok(Box::new(unit))
}
