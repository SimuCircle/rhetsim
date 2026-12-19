//! Hart state, construction and configuration for the RISC-V CPU.

use crate::csr::{self, CsrFile};
use crate::engine::jit::{FastTlbEntry, JitEngine, FAST_TLB_SIZE};
use crate::isa::mmu;
use crate::isa::profile::RiscvCpuType;
use crate::machine::irq::IRQ_LINE_COUNT;
use crate::machine::memory::access_world;
use crate::machine::smp::AtomicMonitor;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
use rhetsim_kit::unit::UnitId;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub(crate) enum MemBackend {
    Flat {
        memory: Vec<u8>,
        uart_output: Vec<u8>,
        uart_addr: u64,
    },
    Bus {
        bus: Arc<MemBus>,
    },
}

/// Opt-in MTTCG context. Present only when the hart runs under a free-running
/// runtime with a shared clock.
pub(crate) struct MttcgContext {
    /// CLINT `mtime` atomic; the `time` CSR and Sstc read it.
    pub(crate) clock: Arc<AtomicU64>,
    /// Bumped by every FENCE.I; remote changes invalidate this hart's JIT the
    /// next time it polls interrupts.
    pub(crate) fence_epoch: Arc<AtomicU64>,
    pub(crate) last_fence_epoch: u64,
    /// Serializes AMO/LR/SC across harts.
    pub(crate) monitor: Arc<AtomicMonitor>,
}

pub(crate) fn priv_name(mode: u8) -> &'static str {
    match mode {
        0 => "U",
        1 => "S",
        3 => "M",
        _ => "?",
    }
}

pub struct RiscvCpu {
    pub(crate) id: UnitId,
    pub(crate) cpu_type: RiscvCpuType,
    pub regs: [u64; 32],
    pub fregs: [u64; 32],
    pub(crate) pc: u64,
    pub halted: bool,
    pub(crate) mem_base: u64,
    /// Boot handoff state set by prepare_boot and applied at realize.
    pub(crate) boot_entry: Option<u64>,
    pub(crate) boot_dtb_addr: Option<u64>,
    pub(crate) insn_count: u64,
    /// Bus initiator id for this hart (distinct from `mhartid`). Platforms
    /// with per-core local CLINT/PLIC views route MMIO by this id.
    pub(crate) initiator: u32,
    /// The hart is parked after executing WFI until an interrupt is pending.
    pub(crate) wfi: bool,
    /// Set by a WFI execution so `exec` can stop at the WFI boundary; the
    /// guest must not run past it before an interrupt is delivered.
    pub(crate) wfi_pulse: bool,
    /// Virtual time accumulated while parked; the `time` CSR is
    /// `insn_count + idle_time`, so idle time advances clocks without
    /// retiring instructions (and without incrementing `minstret`).
    pub(crate) idle_time: u64,
    /// Shared virtual clock (the CLINT mtime) overriding the per-hart
    /// instruction counter, so every hart observes the same `time` value.
    pub(crate) time_source: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    pub(crate) backend: MemBackend,
    pub(crate) mttcg: Option<MttcgContext>,
    pub(crate) csr: CsrFile,
    pub(crate) reservation: Option<u64>,
    pub(crate) priv_mode: u8,
    pub(crate) insn_size: u64,
    pub jit: Option<JitEngine>,
    pub(crate) tlb: mmu::Tlb,
    pub(crate) read_fast_tlb: Box<[FastTlbEntry; FAST_TLB_SIZE]>,
    pub(crate) write_fast_tlb: Box<[FastTlbEntry; FAST_TLB_SIZE]>,
    pub(crate) dram_host_ptr: Option<(*mut u8, u64, u64)>,
    /// Page fault raised by a JIT data-access helper, delivered on block exit.
    pub(crate) jit_fault: Option<(u64, u64)>,
    /// The current instruction wrote `minstret`; suppress its own increment.
    pub(crate) suppress_instret: bool,
    // Diagnostic counters, printed when RHETSIM_JIT_STATS is set.
    pub(crate) slow_loads: u64,
    pub(crate) slow_stores: u64,
    pub(crate) sfence_count: u64,
    pub(crate) satp_writes: u64,
    pub(crate) irq_lines: [Option<Arc<dyn IrqLineSource>>; IRQ_LINE_COUNT],
    /// `mip.STIP`/`mip.SSIP` were raised by the platform supervisor lines and
    /// must be cleared when the line deasserts (M-mode software latches the
    /// same bits for SBI timer injection and must keep working).
    pub(crate) stip_line_owned: bool,
    pub(crate) ssip_line_owned: bool,
    /// Vector register file: 32 registers of VLEN bits (128-bit = 2×u64).
    pub(crate) vregs: [[u64; 2]; 32],
    /// Raw instruction of the current step, used as `stval`/`mtval` on
    /// illegal-instruction traps. The RT-Smart trap handler decodes it to
    /// enable the vector unit lazily and retry the instruction.
    pub(crate) cur_raw: u32,
}

// SAFETY: RiscvCpu's JIT/kernel handles synchronize internally; the CPU is
// driven by exactly one hart thread at a time (Scheduler contract).
unsafe impl Send for RiscvCpu {}
// SAFETY: shared CPU state is either immutable after realize or internally
// synchronized (backend locks); see the Send justification.
unsafe impl Sync for RiscvCpu {}

impl RiscvCpu {
    pub fn new(id: &str, mem_size: usize, mem_base: u64) -> Self {
        Self::new_with_type(id, mem_size, mem_base, RiscvCpuType::default())
    }

    pub fn new_with_type(id: &str, mem_size: usize, mem_base: u64, cpu_type: RiscvCpuType) -> Self {
        Self {
            id: UnitId::new(id),
            cpu_type,
            regs: [0; 32],
            fregs: [0; 32],
            pc: mem_base,
            halted: false,
            boot_entry: None,
            boot_dtb_addr: None,
            mem_base,
            insn_count: 0,
            initiator: 0,
            wfi: false,
            wfi_pulse: false,
            idle_time: 0,
            time_source: None,
            backend: MemBackend::Flat {
                memory: vec![0u8; mem_size],
                uart_output: Vec::new(),
                uart_addr: 0,
            },
            mttcg: None,
            csr: CsrFile::new_with_type(0, cpu_type),
            reservation: None,
            priv_mode: csr::PRV_M,
            insn_size: 4,
            jit: Some(JitEngine::new_for(cpu_type)),
            tlb: mmu::Tlb::new(),
            read_fast_tlb: Box::new([FastTlbEntry::invalid(); FAST_TLB_SIZE]),
            write_fast_tlb: Box::new([FastTlbEntry::invalid(); FAST_TLB_SIZE]),
            dram_host_ptr: None,
            jit_fault: None,
            suppress_instret: false,
            slow_loads: 0,
            slow_stores: 0,
            sfence_count: 0,
            satp_writes: 0,
            irq_lines: std::array::from_fn(|_| None),
            stip_line_owned: false,
            ssip_line_owned: false,
            vregs: [[0; 2]; 32],
            cur_raw: 0,
        }
    }

    pub fn with_bus(id: &str, bus: Arc<MemBus>, mem_base: u64) -> Self {
        Self::with_bus_type(id, bus, mem_base, RiscvCpuType::default())
    }

    pub fn with_bus_type(
        id: &str,
        bus: Arc<MemBus>,
        mem_base: u64,
        cpu_type: RiscvCpuType,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            cpu_type,
            regs: [0; 32],
            fregs: [0; 32],
            pc: mem_base,
            halted: false,
            boot_entry: None,
            boot_dtb_addr: None,
            mem_base,
            insn_count: 0,
            initiator: 0,
            wfi: false,
            wfi_pulse: false,
            idle_time: 0,
            time_source: None,
            backend: MemBackend::Bus { bus },
            mttcg: None,
            csr: CsrFile::new_with_type(0, cpu_type),
            reservation: None,
            priv_mode: csr::PRV_M,
            insn_size: 4,
            jit: Some(JitEngine::new_for(cpu_type)),
            tlb: mmu::Tlb::new(),
            read_fast_tlb: Box::new([FastTlbEntry::invalid(); FAST_TLB_SIZE]),
            write_fast_tlb: Box::new([FastTlbEntry::invalid(); FAST_TLB_SIZE]),
            dram_host_ptr: None,
            jit_fault: None,
            suppress_instret: false,
            slow_loads: 0,
            slow_stores: 0,
            sfence_count: 0,
            satp_writes: 0,
            irq_lines: std::array::from_fn(|_| None),
            stip_line_owned: false,
            ssip_line_owned: false,
            vregs: [[0; 2]; 32],
            cur_raw: 0,
        }
    }

    pub fn cpu_type(&self) -> RiscvCpuType {
        self.cpu_type
    }

    /// Load `data` at `offset` bytes from `mem_base`, returning an error
    /// instead of truncating or silently dropping bus write failures.
    pub fn load_binary(&mut self, data: &[u8], offset: u64) -> OmniResult<()> {
        let id = self.id.as_str().to_string();
        self.validate_load_range(offset, data.len() as u64)?;
        match &mut self.backend {
            MemBackend::Flat { memory, .. } => {
                let start = usize::try_from(offset).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load offset 0x{offset:x} does not fit host usize"
                    ))
                })?;
                let end = start.checked_add(data.len()).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load range overflows at 0x{offset:x}"
                    ))
                })?;
                if end > memory.len() {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load [0x{start:x}..0x{end:x}) exceeds memory size 0x{:x}",
                        memory.len()
                    )));
                }
                memory[start..end].copy_from_slice(data);
                Ok(())
            }
            MemBackend::Bus { bus } => {
                let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load offset 0x{offset:x} overflows address space"
                    ))
                })?;
                let world = access_world(self.priv_mode);
                for (i, &byte) in data.iter().enumerate() {
                    let current = addr.checked_add(i as u64).ok_or_else(|| {
                        OmniError::InvalidConfig(format!(
                            "RISC-V CPU '{id}': load address overflows at offset 0x{offset:x}"
                        ))
                    })?;
                    bus.write(current, MemAccessSize::U8, byte as u64, 0, world)
                        .map_err(|error| {
                            OmniError::InvalidConfig(format!(
                                "RISC-V CPU '{id}': load failed at 0x{current:x}: {error}"
                            ))
                        })?;
                }
                Ok(())
            }
        }
    }

    pub(crate) fn validate_load_range(&self, offset: u64, len: u64) -> OmniResult<()> {
        let id = self.id.as_str();
        match &self.backend {
            MemBackend::Flat { memory, .. } => {
                let start = usize::try_from(offset).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load offset 0x{offset:x} does not fit host usize"
                    ))
                })?;
                let len = usize::try_from(len).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load length 0x{len:x} does not fit host usize"
                    ))
                })?;
                let end = start.checked_add(len).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load range overflows at 0x{offset:x}"
                    ))
                })?;
                if end > memory.len() {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load [0x{start:x}..0x{end:x}) exceeds memory size 0x{:x}",
                        memory.len()
                    )));
                }
            }
            MemBackend::Bus { .. } => {
                let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load offset 0x{offset:x} overflows address space"
                    ))
                })?;
                addr.checked_add(len).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load range overflows at 0x{offset:x}"
                    ))
                })?;
            }
        }
        Ok(())
    }

    pub(crate) fn fill_zero(&mut self, offset: u64, len: u64) -> OmniResult<()> {
        if len == 0 {
            return Ok(());
        }
        let id = self.id.as_str().to_string();
        self.validate_load_range(offset, len)?;
        match &mut self.backend {
            MemBackend::Flat { memory, .. } => {
                let start = usize::try_from(offset).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': zero-fill offset 0x{offset:x} does not fit host usize"
                    ))
                })?;
                let len = usize::try_from(len).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': zero-fill length 0x{len:x} does not fit host usize"
                    ))
                })?;
                let end = start.checked_add(len).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': zero-fill range overflows at 0x{offset:x}"
                    ))
                })?;
                if end > memory.len() {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': zero-fill [0x{start:x}..0x{end:x}) exceeds memory size 0x{:x}",
                        memory.len()
                    )));
                }
                memory[start..end].fill(0);
                Ok(())
            }
            MemBackend::Bus { bus } => {
                let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': zero-fill offset 0x{offset:x} overflows address space"
                    ))
                })?;
                let world = access_world(self.priv_mode);
                for i in 0..len {
                    let current = addr.checked_add(i).ok_or_else(|| {
                        OmniError::InvalidConfig(format!(
                            "RISC-V CPU '{id}': zero-fill address overflows at offset 0x{offset:x}"
                        ))
                    })?;
                    bus.write(current, MemAccessSize::U8, 0, 0, world)
                        .map_err(|error| {
                            OmniError::InvalidConfig(format!(
                                "RISC-V CPU '{id}': zero-fill failed at 0x{current:x}: {error}"
                            ))
                        })?;
                }
                Ok(())
            }
        }
    }
    pub fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
    }

    /// Set the hart ID reported by the `mhartid` CSR. Must be called before
    /// the CPU starts (OpenSBI and Linux use it to identify the hart).
    pub fn set_hartid(&mut self, hartid: u64) {
        self.csr.mhartid = hartid;
    }

    /// Apply the architecture boot handoff recorded by `prepare_boot`:
    /// a0 = hart id, a1 = DTB address (when declared), pc = entry.
    pub fn apply_boot_handoff(&mut self, hart: u32) {
        self.set_reg(10, u64::from(hart));
        if let Some(dtb) = self.boot_dtb_addr {
            self.set_reg(11, dtb);
        }
        if let Some(entry) = self.boot_entry {
            self.pc = entry;
        }
    }

    /// Set the bus initiator id used for this hart's memory accesses.
    pub fn set_initiator(&mut self, initiator: u32) {
        self.initiator = initiator;
    }

    /// Enable or disable the JIT. Trace consumers that need instruction
    /// granularity (`exec` / `cpu`) disable it so every instruction retires
    /// through the interpreter.
    pub fn set_jit_enabled(&mut self, enabled: bool) {
        if enabled {
            if self.jit.is_none() {
                let mut jit = JitEngine::new_for(self.cpu_type);
                if self.mttcg.is_some() {
                    jit.set_mttcg(true);
                }
                self.jit = Some(jit);
            }
        } else {
            self.jit = None;
        }
    }

    /// Enable opt-in MTTCG on this hart. Must be called before the hart starts
    /// executing so generated blocks use the MTTCG fence semantics.
    ///
    /// Idempotent: re-enabling across scheduler slices must not reset
    /// `last_fence_epoch`, or a remote FENCE.I raised in the previous slice
    /// would become invisible to this hart.
    pub fn enable_mttcg(
        &mut self,
        clock: Arc<AtomicU64>,
        fence_epoch: Arc<AtomicU64>,
        monitor: Arc<AtomicMonitor>,
    ) {
        if self.mttcg.is_none() {
            let last_fence_epoch = fence_epoch.load(Ordering::Acquire);
            self.mttcg = Some(MttcgContext {
                clock,
                fence_epoch,
                last_fence_epoch,
                monitor,
            });
            if let Some(jit) = self.jit.as_mut() {
                jit.set_mttcg(true);
            }
        }
    }

    pub fn is_mttcg(&self) -> bool {
        self.mttcg.is_some()
    }

    pub fn jit_enabled(&self) -> bool {
        self.jit.is_some()
    }

    /// Set the JIT tiering threshold. `1` compiles on the first execution;
    /// larger values interpret cold blocks until they are hot.
    pub fn set_jit_hot_threshold(&mut self, threshold: u32) {
        if let Some(jit) = self.jit.as_mut() {
            jit.set_hot_threshold(threshold);
        }
    }

    pub fn set_uart_addr(&mut self, addr: u64) {
        if let MemBackend::Flat { uart_addr, .. } = &mut self.backend {
            *uart_addr = addr;
        }
    }

    pub fn uart_output(&self) -> &[u8] {
        match &self.backend {
            MemBackend::Flat { uart_output, .. } => uart_output,
            MemBackend::Bus { .. } => &[],
        }
    }
    pub fn csr(&self) -> &CsrFile {
        &self.csr
    }
    pub fn csr_mut(&mut self) -> &mut CsrFile {
        &mut self.csr
    }
    pub fn priv_mode(&self) -> u8 {
        self.priv_mode
    }
    pub fn set_priv_mode(&mut self, mode: u8) {
        self.enter_priv(mode);
    }

    /// Switch privilege level; translation caches are mode-sensitive.
    pub(crate) fn enter_priv(&mut self, mode: u8) {
        if mode != self.priv_mode {
            self.priv_mode = mode;
            self.tlb.flush();
            self.flush_fast_tlb();
        }
    }

    pub fn set_dram_direct(&mut self, ptr: *mut u8, base: u64, size: u64) {
        self.dram_host_ptr = Some((ptr, base, size));
    }
}
