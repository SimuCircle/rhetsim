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
    kvm_mp_state, kvm_msi, kvm_msr_entry, kvm_pit_config, kvm_segment, kvm_userspace_memory_region,
    Msrs, KVM_MAX_CPUID_ENTRIES, KVM_MP_STATE_INIT_RECEIVED, KVM_PIT_SPEAKER_DUMMY,
};
use kvm_ioctls::{Cap, Kvm, VcpuExit, VcpuFd, VmFd};
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::host::HostMemory;
use rhetsim_kit::iommu::IommuProgram;
use rhetsim_kit::mem::{GuestMem, MemAccessSize};
use rhetsim_kit::pio::{PioBus, PioHost};
use rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_kit::rhetsim_core::irq::{IrqSink, MsiDesc, MsiSender};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{Unit, UnitId};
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
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

mod backend;
mod cpu;
pub mod memory;
mod regs;
mod run;
mod services;
mod setup;
mod smp;

use memory::GuestMemory;
use regs::{gdt_entry, long_mode_segment, mmio_size, protected_mode_segment, real_mode_segment};
pub use services::WakeLatch;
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
pub(super) const COM1_IRQ: u32 = 4;

/// Guest address of the flat GDT used by protected mode (three entries).
pub const GDT_ADDR: u64 = 0x800;
/// Size of the flat GDT in bytes.
pub const GDT_SIZE: u64 = 24;
/// Page tables reserved at the top of guest RAM in long mode (3 pages).
pub const LONG_MODE_PAGE_TABLES_SIZE: u64 = 3 * PAGE_SIZE as u64;
/// MemBus initiator id for KVM MMIO accesses.
pub(super) const MMIO_INITIATOR: u32 = 0;

/// VMX requires a three-page TSS area outside guest RAM.
pub(super) const TSS_ADDR: usize = 0xfffb_d000;
/// VMX identity-map page, also outside guest RAM.
pub(super) const IDENTITY_MAP_ADDR: u64 = 0xfffb_c000;
/// Guard against a payload that never halts or keeps trapping.
pub(super) const MAX_EXITS: u64 = 1_000_000;

/// Firmware flash images end just below 4 GiB, where the reset vector lives.
pub(super) const FIRMWARE_TOP: u64 = 1 << 32;
/// Largest firmware image that fits in the reset-vector window.
pub(super) const FIRMWARE_MAX_SIZE: usize = 4 * 1024 * 1024;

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

pub(super) fn kvm_err(context: &str, err: impl std::fmt::Display) -> RhetError {
    RhetError::Internal(format!("kvm: {context}: {err}"))
}

/// MMIO read shared by the single-vCPU and SMP exit loops.
///
/// Unmapped addresses follow x86 bus semantics: reads return all ones and
/// writes are ignored. Access-size and device errors propagate unchanged.
pub(super) fn mmio_read(
    host: &KvmHostServices,
    bus: &Option<Arc<MemBus>>,
    addr: u64,
    data: &mut [u8],
) -> RhetResult<()> {
    let size = mmio_size(data.len()).ok_or(RhetError::InvalidAccessSize(data.len() as u8))?;
    {
        let mut pci = host.pci.lock_or_recover();
        if pci.mmio_read(addr, data) {
            return Ok(());
        }
    }
    let Some(bus) = bus.as_ref() else {
        data.fill(0xff);
        return Ok(());
    };
    match bus.read(addr, size, MMIO_INITIATOR, SecurityWorld::Normal) {
        Ok(value) => {
            data.copy_from_slice(&value.to_le_bytes()[..data.len()]);
            Ok(())
        }
        Err(RhetError::AddressNotMapped(_)) => {
            data.fill(0xff);
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// MMIO write shared by the single-vCPU and SMP exit loops.
pub(super) fn mmio_write(
    host: &KvmHostServices,
    bus: &Option<Arc<MemBus>>,
    addr: u64,
    data: &[u8],
) -> RhetResult<()> {
    let size = mmio_size(data.len()).ok_or(RhetError::InvalidAccessSize(data.len() as u8))?;
    {
        let mut pci = host.pci.lock_or_recover();
        if pci.mmio_write(addr, data) {
            return Ok(());
        }
    }
    let Some(bus) = bus.as_ref() else {
        return Ok(());
    };
    let mut bytes = [0u8; 8];
    bytes[..data.len()].copy_from_slice(data);
    match bus.write(
        addr,
        size,
        u64::from_le_bytes(bytes),
        MMIO_INITIATOR,
        SecurityWorld::Normal,
    ) {
        Ok(()) | Err(RhetError::AddressNotMapped(_)) => Ok(()),
        Err(error) => Err(error),
    }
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
    /// Stop latch and join handle for the optional COM1 stdin reader.
    serial_stop: Arc<AtomicBool>,
    serial_thread: Option<std::thread::JoinHandle<()>>,
    /// Debug: count I/O port accesses when the `rhetsim::x86` DEBUG target is enabled.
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

/// Stops a deadline checker from re-delivering signals once the run loop has
/// returned and will not enter `KVM_RUN` again.
pub(super) struct SliceAck<'a>(pub(super) Option<&'a WakeLatch>);

impl Drop for SliceAck<'_> {
    fn drop(&mut self) {
        if let Some(wake) = self.0 {
            wake.acknowledge();
        }
    }
}
