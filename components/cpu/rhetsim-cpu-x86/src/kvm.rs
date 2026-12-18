//! KVM-backed x86 CPU unit.
//!
//! This is the first real x86 execution path in rhetsim: instead of an
//! interpreter, guest code runs on the host's hardware virtualization engine.
//! The initial version is deliberately small:
//!
//! * one vCPU, started in 16-bit real mode, 32-bit protected mode or 64-bit
//!   long mode;
//! * one guest-memory slot backed by a page-aligned host buffer;
//! * COM1 is a 16550-compatible UART with interrupt-driven transmit on IRQ4;
//! * MMIO exits are routed to an optional `MemBus`;
//! * an optional in-kernel irqchip (PIC/IOAPIC/LAPIC) with MSI and GSI
//!   injection.
//!
//! With an in-kernel irqchip a guest `hlt` parks in the kernel until an
//! interrupt arrives instead of returning `KVM_EXIT_HLT`, so guests that need
//! to stop should use an I/O exit port.
//!
//! The real-mode entry point matches where an x86 boot loader starts, so the
//! same lifecycle can grow into the Linux bzImage boot path later.

use crate::console::ConsoleFilter;
use crate::devices::{install_standalone_devices, KvmSharedState};
use crate::fwcfg::FwCfg;
use crate::uart::Serial8250;
use kvm_bindings::{
    kvm_msi, kvm_msr_entry, kvm_pit_config, kvm_segment, kvm_userspace_memory_region, Msrs,
    KVM_MAX_CPUID_ENTRIES, KVM_PIT_SPEAKER_DUMMY,
};
use kvm_ioctls::{Cap, Kvm, VcpuExit, VcpuFd, VmFd};
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::host::HostMemory;
use rhetsim_kit::iommu::IommuProgram;
use rhetsim_kit::mem::{GuestMem, MemAccessSize};
use rhetsim_kit::pio::{PioBus, PioHost, PioPowerAction};
use rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_kit::rhetsim_core::irq::{IrqSink, MsiDesc, MsiSender};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{Unit, UnitCaps, UnitId};
use rhetsim_pci::{PciHost, ROOT_PORT_GSI_BASE};
use rhetsim_virtio_api::iommu::{viot_endpoint, AccessPlatformBackend};
use rhetsim_virtio_api::{
    PcieEndpointAttach, PcieEndpointAttached, PcieEndpointBuilder, PcieEndpointContext,
    PcieEndpointTranslation, RxKicker, VirtioBackend, VirtioPciAttach, VirtioPciAttached,
    VirtioPciHost, VirtioPciHostHandle,
};
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::io::Write as IoWrite;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};

mod memory;
mod regs;
mod services;
mod smp;

use memory::GuestMemory;
use regs::{gdt_entry, long_mode_segment, mmio_size, protected_mode_segment, real_mode_segment};
use services::{slice_expired, DeadlineChecker};
pub(crate) use services::{KvmHostServices, RxKickerState};

/// Host page size used for the KVM memory slot.
pub const PAGE_SIZE: usize = 4096;
/// Default real-mode load address.
pub const DEFAULT_ENTRY: u64 = 0x1000;
/// Default real-mode stack pointer (inside the first 64 KiB).
pub const DEFAULT_STACK: u64 = 0x8000;
/// COM1 data port captured by this backend.
pub const COM1_PORT: u16 = 0x3f8;
/// ISA IRQ line used by COM1.
const COM1_IRQ: u32 = 4;

/// Guest address of the flat GDT used by protected mode (three entries).
pub const GDT_ADDR: u64 = 0x800;
/// Size of the flat GDT in bytes.
pub const GDT_SIZE: u64 = 24;
/// Page tables reserved at the top of guest RAM in long mode (3 pages).
pub const LONG_MODE_PAGE_TABLES_SIZE: u64 = 3 * PAGE_SIZE as u64;
/// MemBus initiator id for KVM MMIO accesses.
const MMIO_INITIATOR: u32 = 0;

/// VMX requires a three-page TSS area outside guest RAM.
const TSS_ADDR: usize = 0xfffb_d000;
/// VMX identity-map page, also outside guest RAM.
const IDENTITY_MAP_ADDR: u64 = 0xfffb_c000;
/// Guard against a payload that never halts or keeps trapping.
const MAX_EXITS: u64 = 1_000_000;

/// Firmware flash images end just below 4 GiB, where the reset vector lives.
const FIRMWARE_TOP: u64 = 1 << 32;
/// Largest firmware image that fits in the reset-vector window.
const FIRMWARE_MAX_SIZE: usize = 4 * 1024 * 1024;

/// Initial privilege/mode of the vCPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuMode {
    /// 16-bit real mode, the x86 reset/boot-loader state.
    #[default]
    Real16,
    /// 32-bit protected mode with flat code/data segments and no paging.
    Protected32,
    /// 64-bit long mode with identity-mapped 2 MiB pages.
    Long64,
}

/// First guest address reserved for long-mode page tables.
///
/// The three page-table pages sit at the top of guest RAM, so payloads and
/// stacks must stay below this address.
pub fn long_mode_reserved_start(memory_size: usize) -> u64 {
    let rounded = memory_size.max(PAGE_SIZE).div_ceil(PAGE_SIZE) * PAGE_SIZE;
    (rounded as u64).saturating_sub(LONG_MODE_PAGE_TABLES_SIZE)
}

fn kvm_err(context: &str, err: impl std::fmt::Display) -> OmniError {
    OmniError::Internal(format!("kvm: {context}: {err}"))
}

/// A KVM x86 vCPU.
pub struct KvmCpu {
    id: UnitId,
    /// VM shared by every vCPU.
    vm: Arc<VmFd>,
    /// vCPU 0 is the BSP; secondaries start in the KVM wait-for-SIPI state.
    vcpus: Vec<VcpuFd>,
    /// Guest RAM registered with the VM.
    mem: Arc<GuestMemory>,
    /// Firmware flash image mapped just below 4 GiB (KVM slot 1), if any.
    firmware_mem: Option<GuestMemory>,
    entry: u64,
    stack: u64,
    halted: bool,
    /// The guest reset the machine instead of powering off.
    reset_requested: bool,
    /// Run `exec` for its budget instead of until the guest halts.
    ///
    /// Set by a bzImage boot, whose guest has no natural halt and would
    /// otherwise block the manifest scheduler forever.
    budgeted_exec: bool,
    /// Scheduler time accumulated towards the next uninterrupted run slice.
    budget_debt_ns: u64,
    /// Backend pause state (driven by ExecutionBackend::pause/resume).
    paused: bool,
    /// Cumulative KVM exits across scheduler slices until reset/halt.
    exec_exits: u64,
    /// Bytes already mirrored to stdout by the console mode.
    console_written: usize,
    /// Drops terminal resize requests emitted by firmware from the mirror.
    console_filter: ConsoleFilter,
    max_exits: u64,
    /// Host stdin feeds the COM1 receive path (firmware console).
    serial_input: bool,
    /// Debug: count I/O port accesses when RHETSIM_X86_DEBUG is set.
    debug_io: bool,
    debug_ports: Mutex<std::collections::HashMap<u16, u64>>,
    /// Mirror COM1 bytes to stdout while the guest runs (CLI manifest mode).
    console: bool,
    /// Initial execution mode used by `reset`.
    mode: CpuMode,
    /// Optional device bus for MMIO exits.
    bus: Option<Arc<MemBus>>,
    /// Generic host-attach service exposed to device component units.
    host: Arc<KvmHostServices>,
    /// Host-side RX kick state for socket/TAP net backends.
    rx: Arc<RxKickerState>,
    /// In-kernel irqchip (PIC/IOAPIC/LAPIC) is available.
    irqchip: bool,
    /// In-kernel PIT is available.
    pit: bool,
    /// Treat an I/O write to this port as a guest exit (debug-exit device).
    io_exit_port: Option<u16>,
    /// Return from `run` when the guest writes this port, without halting.
    stop_io_port: Option<u16>,
}

impl KvmCpu {
    /// Whether `/dev/kvm` can be opened on this host.
    pub fn available() -> bool {
        Kvm::new().is_ok()
    }

    fn bsp(&self) -> &VcpuFd {
        &self.vcpus[0]
    }

    /// Record and (first few times) log an I/O port access for debugging.
    fn note_io(&self, port: u16, out: bool) {
        if !self.debug_io {
            return;
        }
        let mut ports = self.debug_ports.lock_or_recover();
        let count = ports.entry(port).or_insert(0);
        if *count < 3 {
            eprintln!("x86 io {} port={port:#x}", if out { "out" } else { "in" });
        }
        *count += 1;
    }

    fn dump_io_ports(&self) {
        if !self.debug_io {
            return;
        }
        let ports = self.debug_ports.lock_or_recover();
        let mut ports: Vec<_> = ports.iter().collect();
        ports.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        for (port, count) in ports.into_iter().take(12) {
            eprintln!("x86 io port {port:#x}: {count}");
        }
    }

    /// Create a vCPU with `memory_size` bytes of guest RAM at physical 0,
    /// starting in 16-bit real mode.
    pub fn new(id: &str, memory_size: usize) -> OmniResult<Self> {
        Self::new_inner(id, memory_size, CpuMode::Real16, false, 1)
    }

    /// Create a vCPU with an explicit initial execution mode.
    pub fn new_with_mode(id: &str, memory_size: usize, mode: CpuMode) -> OmniResult<Self> {
        Self::new_inner(id, memory_size, mode, false, 1)
    }

    /// Create a vCPU with an in-kernel irqchip (PIC/IOAPIC/LAPIC).
    ///
    /// Note that with an in-kernel irqchip a guest `hlt` parks in the kernel
    /// until an interrupt arrives instead of returning `KVM_EXIT_HLT`; guests
    /// should terminate through [`set_io_exit_port`](Self::set_io_exit_port)
    /// or a similar side effect.
    pub fn new_with_irqchip(id: &str, memory_size: usize, mode: CpuMode) -> OmniResult<Self> {
        Self::new_inner(id, memory_size, mode, true, 1)
    }

    /// Create an SMP VM with `vcpu_count` vCPUs and an in-kernel irqchip.
    ///
    /// Only the BSP (vCPU 0) is configured for the boot protocol; secondaries
    /// stay in KVM's wait-for-SIPI state until the guest sends INIT/SIPI.
    pub fn new_with_irqchip_smp(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        vcpu_count: usize,
    ) -> OmniResult<Self> {
        Self::new_inner(id, memory_size, mode, true, vcpu_count)
    }

    /// Create a VM that starts at the architectural x86 reset vector with a
    /// firmware image (for example `OVMF.fd`) mapped just below 4 GiB.
    pub fn new_with_irqchip_firmware(
        id: &str,
        memory_size: usize,
        vcpu_count: usize,
        firmware: &[u8],
    ) -> OmniResult<Self> {
        let mut cpu = Self::new_inner(id, memory_size, CpuMode::Real16, true, vcpu_count)?;
        cpu.load_firmware(firmware)?;
        cpu.enable_fw_cfg(vcpu_count, None)?;
        Ok(cpu)
    }

    /// Host-side view of this VM's guest RAM.
    pub fn host_memory(&self) -> Arc<dyn HostMemory> {
        Arc::clone(&self.mem) as Arc<dyn HostMemory>
    }

    /// Publish the ACPI tables through the QEMU fw_cfg interface.
    ///
    /// OVMF downloads `etc/table-loader` and `etc/acpi/tables`, patches the
    /// relative pointers/checksums and installs the tables, giving Linux the
    /// FADT/DSDT/MADT/MCFG that describe poweroff, reset, SMP and PCIe.
    pub fn enable_fw_cfg(
        &mut self,
        cpu_count: usize,
        viot_iommu_bdf: Option<u16>,
    ) -> OmniResult<()> {
        let acpi = crate::acpi::firmware_acpi(cpu_count, viot_iommu_bdf)?;
        let fw_cfg = self.host.fw_cfg().ok_or_else(|| {
            OmniError::InvalidConfig(
                "x86 firmware boot requires a rhetsim-x86-fw-cfg unit".to_string(),
            )
        })?;
        let mut fw_cfg = fw_cfg.lock_or_recover();
        *fw_cfg = FwCfg::new();
        fw_cfg.add_file("etc/acpi/tables", acpi.tables);
        fw_cfg.add_file("etc/table-loader", acpi.loader);
        Ok(())
    }

    /// Create a machine-core CPU whose devices are realized as separate units.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_machine(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        vcpu_count: usize,
        pci: Arc<Mutex<PciHost>>,
        irqchip: bool,
        pit: bool,
    ) -> OmniResult<Self> {
        Self::new_inner_impl(
            id,
            memory_size,
            mode,
            irqchip,
            pit,
            vcpu_count,
            Some(pci),
            false,
        )
    }

    pub(crate) fn host_services(&self) -> Arc<KvmHostServices> {
        Arc::clone(&self.host)
    }

    fn new_inner(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        with_irqchip: bool,
        vcpu_count: usize,
    ) -> OmniResult<Self> {
        Self::new_inner_impl(
            id,
            memory_size,
            mode,
            with_irqchip,
            with_irqchip,
            vcpu_count,
            None,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_inner_impl(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        with_irqchip: bool,
        with_pit: bool,
        vcpu_count: usize,
        external_pci: Option<Arc<Mutex<PciHost>>>,
        install_defaults: bool,
    ) -> OmniResult<Self> {
        if vcpu_count == 0 || vcpu_count > 256 {
            return Err(OmniError::InvalidConfig(format!(
                "invalid vCPU count {vcpu_count}"
            )));
        }
        let kvm = Kvm::new().map_err(|e| kvm_err("open /dev/kvm", e))?;
        let vm = Arc::new(kvm.create_vm().map_err(|e| kvm_err("create VM", e))?);
        if kvm.check_extension(Cap::SetTssAddr) {
            vm.set_tss_address(TSS_ADDR)
                .map_err(|e| kvm_err("set TSS address", e))?;
        }
        if kvm.check_extension(Cap::SetIdentityMapAddr) {
            vm.set_identity_map_address(IDENTITY_MAP_ADDR)
                .map_err(|e| kvm_err("set identity-map address", e))?;
        }

        let mem = Arc::new(GuestMemory::new(memory_size)?);
        let region = kvm_userspace_memory_region {
            slot: 0,
            guest_phys_addr: 0,
            memory_size: mem.size() as u64,
            userspace_addr: mem.as_ptr() as u64,
            flags: 0,
        };
        // SAFETY: `userspace_addr`/`memory_size` describe the live, page-aligned
        // buffer owned by `mem`, and slot 0 does not overlap another slot.
        unsafe { vm.set_user_memory_region(region) }
            .map_err(|e| kvm_err("register guest memory", e))?;

        // The in-kernel irqchip must exist before the first vCPU is created.
        // It is opt-in because it changes HLT semantics (the vCPU parks in the
        // kernel waiting for an interrupt instead of exiting to userspace).
        let irqchip = if with_irqchip {
            if !kvm.check_extension(Cap::Irqchip) {
                return Err(OmniError::NotSupported("x86 in-kernel irqchip"));
            }
            vm.create_irq_chip()
                .map_err(|e| kvm_err("create irqchip", e))?;
            true
        } else {
            false
        };

        let pit = if irqchip && with_pit && kvm.check_extension(Cap::Pit2) {
            // The speaker stub makes KVM emulate port 0x61 in sync with PIT
            // channel 2. Linux's TSC calibration polls 0x61 for the channel-2
            // output; without this it spins forever before bringing up APs.
            vm.create_pit2(kvm_pit_config {
                flags: KVM_PIT_SPEAKER_DUMMY,
                pad: [0; 15],
            })
            .is_ok()
        } else {
            false
        };

        let cpuid = kvm
            .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
            .map_err(|e| kvm_err("get supported CPUID", e))?;
        let mut vcpus = Vec::with_capacity(vcpu_count);
        for index in 0..vcpu_count {
            let vcpu = vm
                .create_vcpu(index as u64)
                .map_err(|e| kvm_err("create vCPU", e))?;
            vcpu.set_cpuid2(&cpuid)
                .map_err(|e| kvm_err("set CPUID", e))?;
            vcpus.push(vcpu);
        }

        let pci = external_pci.unwrap_or_else(|| Arc::new(Mutex::new(PciHost::new())));
        let rx = Arc::new(RxKickerState::new());
        let host = Arc::new(KvmHostServices::new(
            Arc::clone(&vm),
            Arc::clone(&mem),
            pci,
            Arc::clone(&rx),
            irqchip,
        ));
        if install_defaults {
            install_standalone_devices(&host, memory_size);
        }
        let mut cpu = Self {
            id: UnitId::new(id),
            vm,
            vcpus,
            mem,
            firmware_mem: None,
            entry: DEFAULT_ENTRY,
            stack: DEFAULT_STACK,
            halted: false,
            reset_requested: false,
            budgeted_exec: false,
            budget_debt_ns: 0,
            paused: false,
            exec_exits: 0,
            console_written: 0,
            console_filter: ConsoleFilter::new(),
            max_exits: MAX_EXITS,
            serial_input: false,
            debug_io: std::env::var_os("RHETSIM_X86_DEBUG").is_some(),
            debug_ports: Mutex::new(std::collections::HashMap::new()),
            console: false,
            mode,
            bus: None,
            host,
            rx,
            irqchip,
            pit,
            io_exit_port: None,
            stop_io_port: None,
        };
        cpu.reset_hart()?;
        Ok(cpu)
    }

    /// Load bytes into guest physical memory.
    pub fn load(&mut self, addr: u64, data: &[u8]) -> OmniResult<()> {
        self.mem.write(addr, data)
    }

    /// Map `firmware` as a writable flash region ending at 4 GiB and reset the
    /// BSP to the architectural reset vector.
    ///
    /// Slot 1 backs the image, so OVMF can execute from the high flash window
    /// and persist its variable store; DRAM remains slot 0.
    pub fn load_firmware(&mut self, firmware: &[u8]) -> OmniResult<()> {
        if firmware.is_empty() {
            return Err(OmniError::InvalidConfig("firmware image is empty".into()));
        }
        if self.firmware_mem.is_some() {
            return Err(OmniError::InvalidConfig(
                "firmware is already loaded".into(),
            ));
        }
        if firmware.len() > FIRMWARE_MAX_SIZE {
            return Err(OmniError::InvalidConfig(format!(
                "firmware image is {} bytes; the reset-vector window holds at most {FIRMWARE_MAX_SIZE}",
                firmware.len()
            )));
        }
        let size = firmware.len().max(PAGE_SIZE).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        let base = FIRMWARE_TOP - size as u64;
        let mem = GuestMemory::new(size)?;
        mem.write(0, firmware)?;
        let region = kvm_userspace_memory_region {
            slot: 1,
            guest_phys_addr: base,
            memory_size: size as u64,
            userspace_addr: mem.as_ptr() as u64,
            flags: 0,
        };
        // SAFETY: the region describes the live, page-aligned firmware buffer
        // owned by `mem`, and slot 1 does not overlap DRAM slot 0.
        unsafe { self.vm.set_user_memory_region(region) }
            .map_err(|e| kvm_err("register firmware memory", e))?;
        self.firmware_mem = Some(mem);
        self.reset_hart()
    }

    /// Read bytes from guest physical memory (tests/debugging).
    pub fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
        self.mem.read(addr, len)
    }

    /// Set the real-mode entry and stack pointers and reset the vCPU to them.
    pub fn set_entry(&mut self, entry: u64, stack: u64) -> OmniResult<()> {
        self.entry = entry;
        self.stack = stack;
        self.reset_hart()
    }

    /// Change the initial execution mode and reset the vCPU.
    pub fn set_mode(&mut self, mode: CpuMode) -> OmniResult<()> {
        self.mode = mode;
        self.reset_hart()
    }

    /// Attach the MemBus used to service MMIO exits.
    pub fn set_bus(&mut self, bus: Arc<MemBus>) {
        self.bus = Some(bus);
    }

    /// BDF of the first attached IOMMU for the ACPI VIOT table.
    pub(crate) fn viot_iommu_bdf(&self) -> Option<u16> {
        self.host.viot_iommu_bdf()
    }

    /// Whether a virtio-console unit claimed host stdin.
    pub(crate) fn host_stdin_claimed(&self) -> bool {
        self.host.stdin_claimed.load(Ordering::SeqCst)
    }

    /// Treat a write to `port` as a guest exit (a minimal debug-exit device).
    pub fn set_io_exit_port(&mut self, port: u16) {
        self.io_exit_port = Some(port);
    }

    /// Return from `run` when the guest writes `port`, without halting.
    ///
    /// This gives the caller a synchronization point to inject an interrupt
    /// while the vCPU is outside `KVM_RUN`, then call `run` again.
    pub fn set_stop_io_port(&mut self, port: u16) {
        self.stop_io_port = Some(port);
    }

    /// Whether the in-kernel PIT was created (requires an irqchip).
    pub fn pit_available(&self) -> bool {
        self.pit
    }

    /// Enable the local APIC through `IA32_APIC_BASE`.
    pub fn enable_lapic(&self) -> OmniResult<()> {
        if !self.irqchip {
            return Err(OmniError::NotSupported("x86 in-kernel irqchip"));
        }
        const IA32_APIC_BASE: u32 = 0x1b;
        // APIC base 0xFEE00000, global enable, BSP.
        const APIC_BASE_ENABLED: u64 = 0xfee0_0900;
        let msrs = Msrs::from_entries(&[kvm_msr_entry {
            index: IA32_APIC_BASE,
            reserved: 0,
            data: APIC_BASE_ENABLED,
        }])
        .map_err(|e| OmniError::Internal(format!("build APIC MSR list: {e}")))?;
        let written = self
            .bsp()
            .set_msrs(&msrs)
            .map_err(|e| kvm_err("set IA32_APIC_BASE", e))?;
        if written != 1 {
            return Err(OmniError::Internal(format!(
                "KVM wrote {written} of 1 APIC MSR entries"
            )));
        }

        // APICBASE.EN alone is not enough: the LAPIC's SVR software-enable bit
        // (register 0xf0) must be set as well. `kvm_lapic_state.regs` is indexed
        // by the APIC register offset.
        let mut sregs = self
            .bsp()
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.apic_base = APIC_BASE_ENABLED;
        self.bsp()
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set APIC base", e))?;

        let mut lapic = self
            .bsp()
            .get_lapic()
            .map_err(|e| kvm_err("get LAPIC state", e))?;
        let svr_offset = 0xf0;
        for (i, byte) in 0x1ffu32.to_le_bytes().iter().enumerate() {
            lapic.regs[svr_offset + i] = *byte as i8;
        }
        self.bsp()
            .set_lapic(&lapic)
            .map_err(|e| kvm_err("set LAPIC state", e))?;
        Ok(())
    }

    /// Inject an interrupt vector through `KVM_SIGNAL_MSI` (LAPIC required).
    pub fn inject_interrupt(&self, vector: u8) -> OmniResult<()> {
        if !self.irqchip {
            return Err(OmniError::NotSupported("x86 in-kernel irqchip"));
        }
        let msi = kvm_msi {
            address_lo: 0xfee0_0000,
            address_hi: 0,
            data: vector as u32,
            flags: 0,
            devid: 0,
            pad: [0; 12],
        };
        let _ret = self
            .vm
            .signal_msi(msi)
            .map_err(|e| kvm_err("signal MSI", e))?;
        // A positive return means the MSI was posted to the LAPIC but not yet
        // injected (KVM asks the caller to retry); the next KVM_RUN delivers
        // it, so there is nothing else to do here.
        Ok(())
    }

    /// Assert or deassert a GSI on the in-kernel interrupt controller.
    pub fn set_irq_line(&self, gsi: u32, level: bool) -> OmniResult<()> {
        if !self.irqchip {
            return Err(OmniError::NotSupported("x86 in-kernel irqchip"));
        }
        self.vm
            .set_irq_line(gsi, level)
            .map_err(|e| kvm_err("set IRQ line", e))
    }

    /// Read a 32-bit LAPIC register by APIC register offset (debug helper).
    pub fn lapic_register(&self, offset: usize) -> OmniResult<u32> {
        if !self.irqchip {
            return Err(OmniError::NotSupported("x86 in-kernel irqchip"));
        }
        let lapic = self
            .bsp()
            .get_lapic()
            .map_err(|e| kvm_err("get LAPIC state", e))?;
        if offset + 4 > lapic.regs.len() {
            return Err(OmniError::InvalidConfig(format!(
                "LAPIC register offset {offset:#x} is out of range"
            )));
        }
        let mut bytes = [0u8; 4];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = lapic.regs[offset + i] as u8;
        }
        Ok(u32::from_le_bytes(bytes))
    }

    /// Current guest RFLAGS (debug helper).
    pub fn rflags(&self) -> OmniResult<u64> {
        self.bsp()
            .get_regs()
            .map(|regs| regs.rflags)
            .map_err(|e| kvm_err("get general registers", e))
    }

    /// Current APIC base from the vCPU segment state (debug helper).
    pub fn apic_base(&self) -> OmniResult<u64> {
        self.bsp()
            .get_sregs()
            .map(|sregs| sregs.apic_base)
            .map_err(|e| kvm_err("get segment registers", e))
    }

    /// Reset the vCPU into its configured mode at `entry` with `stack`.
    fn reset_hart(&mut self) -> OmniResult<()> {
        self.halted = false;
        self.reset_requested = false;
        self.budgeted_exec = false;
        self.budget_debt_ns = 0;
        self.paused = false;
        self.exec_exits = 0;
        self.host.reset_console();
        self.console_written = 0;
        self.console_filter = ConsoleFilter::new();
        self.host.reset_shared();
        if self.firmware_mem.is_some() {
            return self.reset_firmware();
        }
        match self.mode {
            CpuMode::Real16 => self.reset_real16(),
            CpuMode::Protected32 => self.reset_protected32(),
            CpuMode::Long64 => self.reset_long64(),
        }
    }

    /// Put the vCPU into the architectural x86 reset state.
    ///
    /// Firmware starts in real mode with CS:IP = f000:fff0 and the reset-time
    /// control-register values, not at a flat payload entry.
    fn reset_firmware(&mut self) -> OmniResult<()> {
        let mut sregs = self
            .bsp()
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = kvm_segment {
            base: 0xffff_0000,
            limit: 0xffff,
            selector: 0xf000,
            type_: 0xb,
            present: 1,
            dpl: 0,
            db: 0,
            s: 1,
            l: 0,
            g: 0,
            avl: 0,
            unusable: 0,
            padding: 0,
        };
        sregs.ds = real_mode_segment(0x3);
        sregs.es = real_mode_segment(0x3);
        sregs.fs = real_mode_segment(0x3);
        sregs.gs = real_mode_segment(0x3);
        sregs.ss = real_mode_segment(0x3);
        sregs.cr0 = 0x6000_0010;
        sregs.cr3 = 0;
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr8 = 0;
        self.bsp()
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;

        let mut regs = self
            .bsp()
            .get_regs()
            .map_err(|e| kvm_err("get general registers", e))?;
        regs.rax = 0;
        regs.rbx = 0;
        regs.rcx = 0;
        regs.rdx = 0;
        regs.rsi = 0;
        regs.rdi = 0;
        regs.rbp = 0;
        regs.rsp = 0;
        regs.r8 = 0;
        regs.r9 = 0;
        regs.r10 = 0;
        regs.r11 = 0;
        regs.r12 = 0;
        regs.r13 = 0;
        regs.r14 = 0;
        regs.r15 = 0;
        regs.rip = 0xfff0;
        regs.rflags = 0x2;
        self.bsp()
            .set_regs(&regs)
            .map_err(|e| kvm_err("set general registers", e))
    }

    /// Put the vCPU into 16-bit real mode at `entry` with `stack`.
    fn reset_real16(&mut self) -> OmniResult<()> {
        let mut sregs = self
            .bsp()
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = real_mode_segment(0xb);
        sregs.ds = real_mode_segment(0x3);
        sregs.es = real_mode_segment(0x3);
        sregs.fs = real_mode_segment(0x3);
        sregs.gs = real_mode_segment(0x3);
        sregs.ss = real_mode_segment(0x3);
        sregs.cr0 &= !1; // clear CR0.PE
        sregs.cr0 &= !(1 << 31); // clear CR0.PG
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr3 = 0;
        sregs.cr8 = 0;
        self.bsp()
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;
        self.set_flat_regs()
    }

    /// Put the vCPU into 32-bit protected mode with flat segments.
    fn reset_protected32(&mut self) -> OmniResult<()> {
        // GDT: null, 32-bit code (selector 0x08), 32-bit data (selector 0x10).
        let mut gdt = [0u8; 24];
        gdt[8..16].copy_from_slice(&gdt_entry(0x9b, 0xc, 0x000f_ffff).to_le_bytes());
        gdt[16..24].copy_from_slice(&gdt_entry(0x93, 0xc, 0x000f_ffff).to_le_bytes());
        self.mem.write(GDT_ADDR, &gdt)?;

        let mut sregs = self
            .bsp()
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = protected_mode_segment(0x8, 0xb);
        sregs.ds = protected_mode_segment(0x10, 0x3);
        sregs.es = protected_mode_segment(0x10, 0x3);
        sregs.fs = protected_mode_segment(0x10, 0x3);
        sregs.gs = protected_mode_segment(0x10, 0x3);
        sregs.ss = protected_mode_segment(0x10, 0x3);
        sregs.gdt.base = GDT_ADDR;
        sregs.gdt.limit = 0x17;
        sregs.cr0 |= 1; // set CR0.PE
        sregs.cr0 &= !(1 << 31); // clear CR0.PG
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr3 = 0;
        sregs.cr8 = 0;
        self.bsp()
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;
        self.set_flat_regs()
    }

    /// Put the vCPU into 64-bit long mode with an identity-mapped first GiB.
    fn reset_long64(&mut self) -> OmniResult<()> {
        let memory_size = self.mem.size() as u64;
        if memory_size > (1 << 30) {
            return Err(OmniError::InvalidConfig(
                "x86 long mode currently identity-maps at most 1 GiB".into(),
            ));
        }
        let table_base = long_mode_reserved_start(self.mem.size());
        if table_base < 4 * PAGE_SIZE as u64 {
            return Err(OmniError::InvalidConfig(format!(
                "guest memory ({memory_size} bytes) is too small for long-mode page tables"
            )));
        }
        let pdpt = table_base + PAGE_SIZE as u64;
        let pd = table_base + 2 * PAGE_SIZE as u64;

        let mut tables = vec![0u8; LONG_MODE_PAGE_TABLES_SIZE as usize];
        let put = |tables: &mut [u8], offset: usize, value: u64| {
            tables[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };
        // PML4[0] -> PDPT; PDPT[0] -> PD; PD[i] -> i * 2 MiB (2 MiB pages).
        put(&mut tables, 0, pdpt | 0x3);
        put(&mut tables, PAGE_SIZE, pd | 0x3);
        for i in 0..512usize {
            put(
                &mut tables,
                2 * PAGE_SIZE + i * 8,
                (i as u64 * 0x20_0000) | 0x83,
            );
        }
        self.mem.write(table_base, &tables)?;

        // GDT: null, 64-bit code (selector 0x08), 32-bit data (selector 0x10).
        let mut gdt = [0u8; 24];
        gdt[8..16].copy_from_slice(&gdt_entry(0x9b, 0xa, 0x000f_ffff).to_le_bytes());
        gdt[16..24].copy_from_slice(&gdt_entry(0x93, 0xc, 0x000f_ffff).to_le_bytes());
        self.mem.write(GDT_ADDR, &gdt)?;

        let mut sregs = self
            .bsp()
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = long_mode_segment(0x8, 0xb, true);
        sregs.ds = long_mode_segment(0x10, 0x3, false);
        sregs.es = long_mode_segment(0x10, 0x3, false);
        sregs.fs = long_mode_segment(0x10, 0x3, false);
        sregs.gs = long_mode_segment(0x10, 0x3, false);
        sregs.ss = long_mode_segment(0x10, 0x3, false);
        sregs.gdt.base = GDT_ADDR;
        sregs.gdt.limit = 0x17;
        sregs.cr3 = table_base;
        sregs.cr4 = 0x20; // CR4.PAE
        sregs.cr0 |= 1; // set CR0.PE
        sregs.cr0 |= 1 << 31; // set CR0.PG
        sregs.efer = 0x100 | 0x400; // EFER.LME | EFER.LMA
        sregs.cr8 = 0;
        self.bsp()
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;
        self.set_flat_regs()
    }

    fn set_flat_regs(&mut self) -> OmniResult<()> {
        let mut regs = self
            .bsp()
            .get_regs()
            .map_err(|e| kvm_err("get general registers", e))?;
        regs.rip = self.entry;
        regs.rsp = self.stack;
        regs.rflags = 0x2;
        self.bsp()
            .set_regs(&regs)
            .map_err(|e| kvm_err("set general registers", e))?;
        Ok(())
    }

    /// Run until the guest halts (or an unsupported exit is encountered).
    ///
    /// Returns the number of KVM exits handled.
    pub fn run(&mut self) -> OmniResult<u64> {
        if self.halted || self.paused {
            return Ok(0);
        }
        if self.vcpus.len() != 1 {
            return Err(OmniError::NotSupported(
                "use run_smp for a multi-vCPU x86 VM",
            ));
        }
        // kvm-ioctls 0.17+ borrows the vCPU mutably for the exit data slices;
        // keep it outside `self` while the loop accesses the rest of the CPU.
        let mut vcpu = self.vcpus.pop().expect("single vCPU");
        let result = self.run_one(&mut vcpu);
        self.vcpus.push(vcpu);
        result
    }

    fn run_one(&mut self, vcpu: &mut VcpuFd) -> OmniResult<u64> {
        self.run_one_inner(vcpu, None, None)
    }

    fn run_one_inner(
        &mut self,
        vcpu: &mut VcpuFd,
        deadline: Option<Instant>,
        expired: Option<&AtomicBool>,
    ) -> OmniResult<u64> {
        let _rx_guard = self.rx.register();
        let mut exits = 0u64;
        loop {
            if slice_expired(deadline, expired) {
                return Ok(exits);
            }
            if self.max_exits != 0 && self.exec_exits >= self.max_exits {
                self.dump_io_ports();
                if self.debug_io {
                    if let Ok(regs) = vcpu.get_regs() {
                        eprintln!(
                            "x86 max-exits rip={:#x} rflags={:#x}",
                            regs.rip, regs.rflags
                        );
                        if let Some(fw) = self.firmware_mem.as_ref() {
                            let base = FIRMWARE_TOP - fw.size() as u64;
                            if regs.rip >= base && regs.rip < FIRMWARE_TOP {
                                if let Ok(bytes) = fw.read(regs.rip - base, 16) {
                                    eprintln!("x86 firmware bytes at rip: {bytes:02x?}");
                                }
                            }
                        }
                        let start = regs.rip.saturating_sub(16);
                        if let Ok(bytes) = self.mem.read(start, 48) {
                            eprintln!("x86 DRAM @ {start:#x}: {bytes:02x?}");
                        }
                        eprintln!("x86 rsp={:#x}", regs.rsp);
                        if let Ok(stack) = self.mem.read(regs.rsp, 48) {
                            eprintln!("x86 stack @ {:#x}: {stack:02x?}", regs.rsp);
                            let ret = u64::from_le_bytes(stack[..8].try_into().unwrap_or_default());
                            eprintln!("x86 return address: {ret:#x}");
                            let start = ret.saturating_sub(24);
                            if let Ok(code) = self.mem.read(start, 64) {
                                eprintln!("x86 caller @ {start:#x}: {code:02x?}");
                            }
                        }
                    }
                    if let Ok(sregs) = vcpu.get_sregs() {
                        eprintln!(
                            "x86 max-exits cr0={:#x} cr3={:#x} cr4={:#x} efer={:#x} cs={:#x} base={:#x} l={}",
                            sregs.cr0,
                            sregs.cr3,
                            sregs.cr4,
                            sregs.efer,
                            sregs.cs.selector,
                            sregs.cs.base,
                            sregs.cs.l
                        );
                    }
                }
                return Err(OmniError::Timeout(format!(
                    "x86 vCPU exceeded {} exits without halting",
                    self.max_exits
                )));
            }
            if self.rx.take_pending() {
                self.poll_virtio_rx()?;
            }
            let exit = match vcpu.run() {
                Ok(exit) => exit,
                Err(error) if matches!(error.errno(), libc::EAGAIN | libc::EINTR) => {
                    if self.rx.take_pending() {
                        self.poll_virtio_rx()?;
                    }
                    if slice_expired(deadline, expired) {
                        return Ok(exits);
                    }
                    continue;
                }
                Err(error) => return Err(kvm_err("KVM_RUN", error)),
            };
            self.exec_exits += 1;
            exits += 1;
            match exit {
                VcpuExit::IoOut(port, data) => {
                    self.note_io(port, true);
                    let handled = self.host.pio.write(port, data);
                    if !handled && port == 0x402 {
                        // QEMU debug console used by firmware DEBUG builds.
                        for &byte in data {
                            eprint!("{}", byte as char);
                        }
                    }
                    self.flush_console();
                    if let Some(action) = self.host.take_power_request() {
                        if std::env::var_os("RHETSIM_X86_DEBUG").is_some() {
                            eprintln!("x86 guest shutdown requested via port {port:#x}");
                        }
                        self.reset_requested = action == PioPowerAction::Reset;
                        self.halted = true;
                        if self.console {
                            let _ = std::io::stdout().flush();
                        }
                        return Ok(exits);
                    }
                    if self.stop_io_port == Some(port) {
                        return Ok(exits);
                    }
                    if self.io_exit_port == Some(port) {
                        self.halted = true;
                        if self.console {
                            let _ = std::io::stdout().flush();
                        }
                        return Ok(exits);
                    }
                }
                VcpuExit::IoIn(port, data) => {
                    self.note_io(port, false);
                    if !self.host.pio.read(port, data) {
                        data.fill(0);
                    }
                }
                VcpuExit::MmioRead(addr, data) => self.mmio_read(addr, data)?,
                VcpuExit::MmioWrite(addr, data) => self.mmio_write(addr, data)?,
                VcpuExit::Hlt => {
                    self.halted = true;
                    if self.console {
                        let _ = std::io::stdout().flush();
                    }
                    return Ok(exits);
                }
                VcpuExit::Shutdown => {
                    self.halted = true;
                    return Err(OmniError::Internal(
                        "x86 vCPU shutdown (triple fault?)".into(),
                    ));
                }
                VcpuExit::FailEntry(reason, cpu) => {
                    return Err(OmniError::Internal(format!(
                        "x86 vCPU entry failed: reason={reason:#x} cpu={cpu}"
                    )));
                }
                VcpuExit::Intr => {}
                other => {
                    return Err(OmniError::Internal(format!(
                        "unhandled x86 KVM exit: {other:?}"
                    )));
                }
            }
        }
    }

    /// Number of vCPUs in this VM.
    pub fn vcpu_count(&self) -> usize {
        self.vcpus.len()
    }

    /// Guest RAM size in bytes.
    pub fn memory_size(&self) -> usize {
        self.mem.size()
    }

    /// Set up the vCPU for the Linux bzImage 32-bit boot protocol.
    ///
    /// The kernel is entered in 32-bit protected mode with paging disabled,
    /// using the protocol-mandated `__BOOT_CS` (0x10) / `__BOOT_DS` (0x18)
    /// selectors, with `%esi` pointing at `boot_params`.
    pub fn boot_bzimage(&mut self, boot_params: u64, entry: u64) -> OmniResult<()> {
        // GDT: null, reserved, 32-bit code (0x10), 32-bit data (0x18).
        let mut gdt = [0u8; 32];
        gdt[16..24].copy_from_slice(&gdt_entry(0x9b, 0xc, 0x000f_ffff).to_le_bytes());
        gdt[24..32].copy_from_slice(&gdt_entry(0x93, 0xc, 0x000f_ffff).to_le_bytes());
        self.mem.write(GDT_ADDR, &gdt)?;

        let mut sregs = self
            .bsp()
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = protected_mode_segment(0x10, 0xb);
        sregs.ds = protected_mode_segment(0x18, 0x3);
        sregs.es = protected_mode_segment(0x18, 0x3);
        sregs.fs = protected_mode_segment(0x18, 0x3);
        sregs.gs = protected_mode_segment(0x18, 0x3);
        sregs.ss = protected_mode_segment(0x18, 0x3);
        sregs.gdt.base = GDT_ADDR;
        sregs.gdt.limit = 0x1f;
        sregs.cr0 |= 1; // set CR0.PE
        sregs.cr0 &= !(1 << 31); // clear CR0.PG
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr3 = 0;
        sregs.cr8 = 0;
        self.bsp()
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;

        let mut regs = self
            .bsp()
            .get_regs()
            .map_err(|e| kvm_err("get general registers", e))?;
        regs.rip = entry;
        regs.rsi = boot_params;
        regs.rbp = 0;
        regs.rdi = 0;
        regs.rbx = 0;
        regs.rsp = 0;
        regs.rflags = 0x2; // interrupts disabled
        self.bsp()
            .set_regs(&regs)
            .map_err(|e| kvm_err("set general registers", e))?;

        self.halted = false;
        self.budgeted_exec = true;
        self.budget_debt_ns = 0;
        self.paused = false;
        self.exec_exits = 0;
        self.host.reset_console();
        self.console_written = 0;
        self.console_filter = ConsoleFilter::new();
        self.host.reset_shared();
        Ok(())
    }

    /// Bytes written to COM1 so far.
    pub fn output(&self) -> Vec<u8> {
        self.host.console_output()
    }

    fn poll_virtio_rx(&self) -> OmniResult<()> {
        self.host.poll_pci_rx()
    }

    fn mmio_read(&self, addr: u64, data: &mut [u8]) -> OmniResult<()> {
        {
            let mut pci = self.host.pci.lock_or_recover();
            if pci.mmio_read(addr, data) {
                return Ok(());
            }
        }
        let bus = self.bus.as_ref().ok_or(OmniError::AddressNotMapped(addr))?;
        let size = mmio_size(data.len()).ok_or(OmniError::InvalidAccessSize(data.len() as u8))?;
        let value = bus.read(addr, size, MMIO_INITIATOR, SecurityWorld::Normal)?;
        data.copy_from_slice(&value.to_le_bytes()[..data.len()]);
        Ok(())
    }

    fn mmio_write(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
        {
            let mut pci = self.host.pci.lock_or_recover();
            if pci.mmio_write(addr, data) {
                return Ok(());
            }
        }
        let bus = self.bus.as_ref().ok_or(OmniError::AddressNotMapped(addr))?;
        let size = mmio_size(data.len()).ok_or(OmniError::InvalidAccessSize(data.len() as u8))?;
        let mut bytes = [0u8; 8];
        bytes[..data.len()].copy_from_slice(data);
        bus.write(
            addr,
            size,
            u64::from_le_bytes(bytes),
            MMIO_INITIATOR,
            SecurityWorld::Normal,
        )
    }

    /// Whether the guest halted.
    pub fn halted(&self) -> bool {
        self.halted
    }

    /// Whether the guest asked for a reset (reboot) instead of a poweroff.
    pub fn reset_requested(&self) -> bool {
        self.reset_requested
    }

    /// Override the exit guard (mainly for tests).
    pub fn set_max_exits(&mut self, max_exits: u64) {
        self.max_exits = max_exits;
    }

    /// Feed host stdin into the COM1 receive path (firmware console input).
    ///
    /// This is opt-in because bzImage guests use the virtio-console for
    /// stdin; two readers would split the input stream.
    pub fn spawn_serial_input(&mut self) {
        if self.serial_input {
            return;
        }
        self.serial_input = true;
        let Some(uart) = self.host.console_uart() else {
            return;
        };
        let vm = Arc::clone(&self.vm);
        std::thread::spawn(move || {
            use std::io::Read;
            let mut stdin = std::io::stdin();
            let mut buffer = [0u8; 64];
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let assert = {
                            let mut uart = uart.lock_or_recover();
                            for &byte in &buffer[..count] {
                                uart.push_rx(byte);
                            }
                            uart.irq_asserted()
                        };
                        if assert {
                            let _ = vm.set_irq_line(COM1_IRQ, true);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
    }

    /// Mirror COM1 output to stdout as the guest runs.
    pub fn set_console(&mut self, enabled: bool) {
        self.console = enabled;
        if enabled {
            self.console_written = self.host.console_output().len();
        }
    }

    /// Push new UART output to stdout when console mode is enabled.
    fn flush_console(&mut self) {
        if !self.console {
            return;
        }
        let output = self.host.console_output();
        if output.len() > self.console_written {
            let filtered = self.console_filter.filter(&output[self.console_written..]);
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(&filtered);
            let _ = stdout.flush();
            self.console_written = output.len();
        }
    }
}

impl Unit for KvmCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-cpu-x86"
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE | UnitCaps::IRQ_SINK
    }

    fn shared_handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        Some(VirtioPciHostHandle::erase(self.host.clone()))
    }

    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        Some(Arc::clone(&self.host.irq_sink) as Arc<dyn IrqSink>)
    }

    fn host_memory(&self) -> Option<Arc<dyn HostMemory>> {
        Some(KvmCpu::host_memory(self))
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.reset_hart()
    }

    fn reset_requested(&self) -> bool {
        KvmCpu::reset_requested(self)
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }

    fn get_property(&self, key: &str) -> Option<String> {
        match key {
            "console" => Some(self.console.to_string()),
            _ => None,
        }
    }

    fn set_property(&mut self, key: &str, value: &str) -> OmniResult<()> {
        match key {
            "console" => {
                let enabled = matches!(value, "1" | "true" | "on" | "yes");
                self.set_console(enabled);
                Ok(())
            }
            _ => Err(OmniError::NotSupported("set_property")),
        }
    }
}

impl ExecutionBackend for KvmCpu {
    fn exec(&mut self, budget_ns: u64) -> OmniResult<u64> {
        if self.halted || self.paused || budget_ns == 0 {
            return Ok(0);
        }
        // A bzImage guest never halts, and an SMP VM needs one host thread per
        // vCPU. Both run for the scheduler's budget and resume on the next
        // call; the vCPU state survives the stop/join cycle. Small scheduler
        // quanta are accumulated so the guest gets uninterrupted slices: the
        // kernel's early timer probing fails if it is stopped every few ms.
        if self.budgeted_exec || self.vcpus.len() > 1 {
            const MIN_SLICE_NS: u64 = 100_000_000;
            const MAX_SLICE_NS: u64 = 1_000_000_000;
            self.budget_debt_ns = self.budget_debt_ns.saturating_add(budget_ns);
            if self.budget_debt_ns < MIN_SLICE_NS {
                return Ok(budget_ns);
            }
            let slice_ns = self.budget_debt_ns.min(MAX_SLICE_NS);
            self.budget_debt_ns -= slice_ns;
            let console = self.console;
            let mut filter = std::mem::take(&mut self.console_filter);
            let result = self.run_smp(Duration::from_nanos(slice_ns), &mut |chunk| {
                if console {
                    let filtered = filter.filter(chunk);
                    let mut stdout = std::io::stdout();
                    let _ = stdout.write_all(&filtered);
                    let _ = stdout.flush();
                }
                true
            });
            self.console_filter = filter;
            result?;
            return Ok(budget_ns);
        }
        // Flat single-vCPU payloads run in a bounded host slice: a deadline
        // checker interrupts a blocked KVM_RUN with SIGUSR1 so exec() honors
        // budget_ns, while the VcpuFd and cumulative exit guard survive.
        if self.vcpus.len() != 1 {
            return Err(OmniError::NotSupported(
                "use run_smp for a multi-vCPU x86 VM",
            ));
        }
        let mut vcpu = self.vcpus.pop().expect("single vCPU");
        let deadline = Instant::now() + Duration::from_nanos(budget_ns);
        let expired = Arc::new(AtomicBool::new(false));
        let checker = DeadlineChecker::arm(deadline, Arc::clone(&expired));
        let result = self.run_one_inner(&mut vcpu, Some(deadline), Some(&expired));
        drop(checker);
        self.vcpus.push(vcpu);
        result?;
        Ok(budget_ns)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.reset_hart()
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> OmniResult<()> {
        self.paused = true;
        Ok(())
    }

    fn resume(&mut self) -> OmniResult<()> {
        self.paused = false;
        Ok(())
    }

    fn save_state(&self) -> OmniResult<Vec<u8>> {
        Err(OmniError::NotSupported("x86 kvm snapshot"))
    }

    fn load_state(&mut self, _data: &[u8]) -> OmniResult<()> {
        Err(OmniError::NotSupported("x86 kvm snapshot"))
    }

    fn backend_name(&self) -> &'static str {
        "kvm"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_memory_host_view_round_trips() {
        let memory = GuestMemory::new(4096).expect("guest memory");
        assert_eq!(memory.base(), 0);
        assert_eq!(memory.size(), 4096);
        memory.write_bytes(0x20, &[1, 2, 3, 4]).expect("write");
        let mut out = [0u8; 4];
        memory.read_bytes(0x20, &mut out).expect("read");
        assert_eq!(out, [1, 2, 3, 4]);
        assert!(memory.read_bytes(4094, &mut out).is_err());
        let (ptr, base, size) = memory.host_info();
        assert!(!ptr.is_null());
        assert_eq!((base, size), (0, 4096));
    }
}
