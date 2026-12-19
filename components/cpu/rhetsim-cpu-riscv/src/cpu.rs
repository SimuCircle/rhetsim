//! RiscvCpu — RV64IMAC interpreter with M/S privilege modes and Sv39 MMU

use crate::csr::{self, CsrFile};
use crate::decode::{decode, decode_compressed, Instruction};
use crate::fp;
use crate::jit::{FastTlbEntry, HelperContext, JitCpuState, JitEngine, FAST_TLB_SIZE};
use crate::mmu;
use crate::pmp;
use crate::profile::RiscvCpuType;
use crate::rvv_census;
use crate::smp::AtomicMonitor;
use goblin::elf::program_header::PT_LOAD;
use goblin::elf::Elf;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::boot::{AssetKind, BootContext, BootProtocol, MachineCoreControl};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::diag::trace as trace_cat;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::{access_mask, apply_atomic_op, AtomicOp, MemAccessSize};
use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
use rhetsim_kit::rhetsim_core::irq::{IrqLineId, IrqProvider, TimerSource};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

mod bitmanip;
mod execute;
mod fp_exec;
mod thead;
mod vector_alu;
mod vector_cfg;
mod vector_fp;
mod vector_mem;

enum MemBackend {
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
struct MttcgContext {
    /// CLINT `mtime` atomic; the `time` CSR and Sstc read it.
    clock: Arc<AtomicU64>,
    /// Bumped by every FENCE.I; remote changes invalidate this hart's JIT the
    /// next time it polls interrupts.
    fence_epoch: Arc<AtomicU64>,
    last_fence_epoch: u64,
    /// Serializes AMO/LR/SC across harts.
    monitor: Arc<AtomicMonitor>,
}

/// Size of a vector register group in registers, as an exact rational.
///
/// The vector ISA derives an operand's EMUL from its element width (EEW),
/// the configured SEW and LMUL: `EMUL = (EEW/SEW) * LMUL`. All widths and
/// LMULs are powers of two, so the fraction is exact. Fractional EMULs
/// occupy part of one register; Spike models them as `max(1, EMUL)` for
/// stepping and treats alignment as vacuous.
#[derive(Clone, Copy)]
struct Emul {
    num: u64,
    den: u64,
}

impl Emul {
    fn new(eew: u64, vsew: u64, lmul_num: u64, lmul_den: u64) -> Self {
        Self {
            num: eew * lmul_num,
            den: vsew * lmul_den,
        }
    }

    /// Register count used for group stepping and overlap intervals.
    fn regs(self) -> u64 {
        if self.num >= self.den {
            self.num / self.den
        } else {
            1
        }
    }

    /// RVV requires 1/8 <= EMUL <= 8.
    fn legal(self) -> bool {
        self.num * 8 >= self.den && self.num <= 8 * self.den
    }

    /// Group-base alignment: only integer EMULs constrain the register
    /// number; fractional groups may start at any register.
    fn aligned(self, base: u8) -> bool {
        self.num < self.den || u64::from(base) % (self.num / self.den) == 0
    }
}

/// Spike's `is_overlapped`: register-group intervals [start, start+size).
fn groups_overlap(a_start: u64, a_size: u64, b_start: u64, b_size: u64) -> bool {
    let a_size = a_size.max(1);
    let b_size = b_size.max(1);
    let a_end = a_start + a_size;
    let b_end = b_start + b_size;
    a_end.max(b_end) - a_start.min(b_start) < a_size + b_size
}

/// Alignment for a group of `regs` whole registers (whole-register moves).
fn reg_group_aligned(base: u8, regs: u64) -> bool {
    regs <= 1 || u64::from(base) % regs == 0
}

/// Spike's `is_overlapped_widen`, used when a narrow source is widened into
/// a destination group of twice the size.
fn groups_overlap_widen(a_start: u64, a_size: u64, b_start: u64, b_size: u64) -> bool {
    let a_size = a_size.max(1);
    let b_size = b_size.max(1);
    let a_end = a_start + a_size;
    let b_end = b_start + b_size;
    if a_start < b_start
        && groups_overlap(a_start, a_size, b_start, b_size)
        && !groups_overlap(a_start, a_size, b_start + b_size, b_size)
    {
        return false;
    }
    a_end.max(b_end) - a_start.min(b_start) < a_size + b_size
}

/// RISC-V 本地中断输入线。
///
/// 这些线由平台层连接到 CLINT/PLIC，CPU 在每次检查中断前轮询并同步到
/// `mip` 对应位。未连接的线保持原有行为（测试里可以直接写 `mip`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiscvIrqLine {
    /// Machine software interrupt (CLINT MSIP)
    MSoft = 0,
    /// Machine timer interrupt (CLINT MTIP)
    MTimer = 1,
    /// Machine external interrupt (PLIC M-mode context)
    MExt = 2,
    /// Supervisor external interrupt (PLIC S-mode context)
    SExt = 3,
    /// Supervisor software interrupt (CLINT `sip` window, K230)
    SSoft = 4,
    /// Supervisor timer interrupt (CLINT `stimecmp` window, K230)
    STimer = 5,
}

const IRQ_LINE_COUNT: usize = 6;

/// Security world derived from the current privilege (SEC-DEC-A:
/// M -> Secure, S/U -> Normal).
fn access_world(priv_mode: u8) -> SecurityWorld {
    if priv_mode == csr::PRV_M {
        SecurityWorld::Secure
    } else {
        SecurityWorld::Normal
    }
}

fn priv_name(mode: u8) -> &'static str {
    match mode {
        0 => "U",
        1 => "S",
        3 => "M",
        _ => "?",
    }
}

fn amo_op(funct5: u8) -> AtomicOp {
    match funct5 {
        0x01 => AtomicOp::Swap,
        0x00 => AtomicOp::Add,
        0x04 => AtomicOp::Xor,
        0x0C => AtomicOp::And,
        0x08 => AtomicOp::Or,
        0x10 => AtomicOp::Min,
        0x14 => AtomicOp::Max,
        0x18 => AtomicOp::MinU,
        0x1C => AtomicOp::MaxU,
        _ => AtomicOp::Add,
    }
}

pub struct RiscvCpu {
    id: UnitId,
    cpu_type: RiscvCpuType,
    pub regs: [u64; 32],
    pub fregs: [u64; 32],
    pc: u64,
    pub halted: bool,
    mem_base: u64,
    /// Boot handoff state set by prepare_boot and applied at realize.
    boot_entry: Option<u64>,
    boot_dtb_addr: Option<u64>,
    insn_count: u64,
    /// Bus initiator id for this hart (distinct from `mhartid`). Platforms
    /// with per-core local CLINT/PLIC views route MMIO by this id.
    initiator: u32,
    /// The hart is parked after executing WFI until an interrupt is pending.
    wfi: bool,
    /// Set by a WFI execution so `exec` can stop at the WFI boundary; the
    /// guest must not run past it before an interrupt is delivered.
    wfi_pulse: bool,
    /// Virtual time accumulated while parked; the `time` CSR is
    /// `insn_count + idle_time`, so idle time advances clocks without
    /// retiring instructions (and without incrementing `minstret`).
    idle_time: u64,
    /// Shared virtual clock (the CLINT mtime) overriding the per-hart
    /// instruction counter, so every hart observes the same `time` value.
    time_source: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    backend: MemBackend,
    mttcg: Option<MttcgContext>,
    csr: CsrFile,
    reservation: Option<u64>,
    priv_mode: u8,
    insn_size: u64,
    pub jit: Option<JitEngine>,
    tlb: mmu::Tlb,
    read_fast_tlb: Box<[FastTlbEntry; FAST_TLB_SIZE]>,
    write_fast_tlb: Box<[FastTlbEntry; FAST_TLB_SIZE]>,
    dram_host_ptr: Option<(*mut u8, u64, u64)>,
    /// Page fault raised by a JIT data-access helper, delivered on block exit.
    jit_fault: Option<(u64, u64)>,
    /// The current instruction wrote `minstret`; suppress its own increment.
    suppress_instret: bool,
    // Diagnostic counters, printed when RHETSIM_JIT_STATS is set.
    slow_loads: u64,
    slow_stores: u64,
    sfence_count: u64,
    satp_writes: u64,
    irq_lines: [Option<Arc<dyn IrqLineSource>>; IRQ_LINE_COUNT],
    /// `mip.STIP`/`mip.SSIP` were raised by the platform supervisor lines and
    /// must be cleared when the line deasserts (M-mode software latches the
    /// same bits for SBI timer injection and must keep working).
    stip_line_owned: bool,
    ssip_line_owned: bool,
    /// Vector register file: 32 registers of VLEN bits (128-bit = 2×u64).
    vregs: [[u64; 2]; 32],
    /// Raw instruction of the current step, used as `stval`/`mtval` on
    /// illegal-instruction traps. The RT-Smart trap handler decodes it to
    /// enable the vector unit lazily and retry the instruction.
    cur_raw: u32,
}

// SAFETY: RiscvCpu's JIT/kernel handles synchronize internally; the CPU is
// driven by exactly one hart thread at a time (Scheduler contract).
unsafe impl Send for RiscvCpu {}
// SAFETY: shared CPU state is either immutable after realize or internally
// synchronized (backend locks); see the Send justification.
unsafe impl Sync for RiscvCpu {}

#[derive(Clone, Copy, Default)]
pub(super) struct AccessSegment {
    pub(super) pa: u64,
    pub(super) len: u64,
}

pub(super) struct AccessSegments {
    segments: [AccessSegment; 2],
    count: usize,
}

impl AccessSegments {
    fn new() -> Self {
        Self {
            segments: [AccessSegment::default(); 2],
            count: 0,
        }
    }

    fn push(&mut self, segment: AccessSegment) {
        self.segments[self.count] = segment;
        self.count += 1;
    }

    pub(super) fn len(&self) -> usize {
        self.count
    }

    pub(super) fn first_pa(&self) -> Option<u64> {
        (self.count > 0).then_some(self.segments[0].pa)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = AccessSegment> + '_ {
        self.segments[..self.count].iter().copied()
    }
}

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

    fn validate_load_range(&self, offset: u64, len: u64) -> OmniResult<()> {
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

    fn fill_zero(&mut self, offset: u64, len: u64) -> OmniResult<()> {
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

    pub fn pc(&self) -> u64 {
        self.pc
    }
    pub fn reg(&self, idx: usize) -> u64 {
        self.regs[idx]
    }

    /// Floating-point register bit pattern (NaN-boxed for single precision).
    pub fn freg(&self, idx: usize) -> u64 {
        self.fregs[idx]
    }

    /// Read guest physical memory. Intended for tests and diagnostics; normal
    /// data access goes through the MMU and the bus.
    pub fn read_phys(&self, addr: u64, size: usize) -> u64 {
        self.phys_read(addr, size)
    }

    /// JIT counters `(compiled blocks, executions, invalidations, fallbacks)`
    /// when the JIT is enabled.
    pub fn jit_stats(&self) -> Option<(u64, u64, u64, u64)> {
        self.jit.as_ref().map(|jit| {
            let (compiles, executions, invalidations) = jit.stats();
            (compiles, executions, invalidations, jit.fallback_count())
        })
    }
    pub fn set_reg(&mut self, idx: usize, val: u64) {
        if idx != 0 && idx < 32 {
            self.regs[idx] = val;
        }
    }
    pub fn is_halted(&self) -> bool {
        self.halted
    }
    pub fn insn_count(&self) -> u64 {
        self.insn_count
    }

    /// Virtual time observed by the `time` CSR and the Sstc comparator.
    pub fn time(&self) -> u64 {
        if let Some(ctx) = &self.mttcg {
            return ctx.clock.load(Ordering::Acquire);
        }
        if let Some(source) = &self.time_source {
            return source();
        }
        self.insn_count.saturating_add(self.idle_time)
    }

    /// Use a shared clock (the CLINT mtime) for `time` and Sstc deadlines.
    pub fn set_time_source(&mut self, source: Arc<dyn Fn() -> u64 + Send + Sync>) {
        self.time_source = Some(source);
    }

    /// Whether the hart executed WFI and is waiting for an interrupt.
    pub fn is_waiting_for_interrupt(&self) -> bool {
        self.wfi
    }

    /// Advance virtual time for a hart that is parked in WFI. No instructions
    /// retire and `minstret` does not change.
    pub fn advance_idle_time(&mut self, ticks: u64) {
        self.idle_time = self.idle_time.saturating_add(ticks);
    }

    /// Poll the interrupt lines; if a locally enabled interrupt is pending,
    /// leave WFI. Returns whether the hart was waiting and is now awake.
    pub fn wake_from_wfi(&mut self) -> bool {
        if !self.wfi {
            return false;
        }
        self.sync_irq_lines();
        if self.csr.mip & self.csr.mie != 0 {
            self.wfi = false;
            true
        } else {
            false
        }
    }

    /// Poll the interrupt lines into `mip` without leaving WFI.
    pub fn sync_interrupts(&mut self) {
        self.sync_irq_lines();
    }

    /// Leave WFI without a pending interrupt. WFI is architecturally allowed
    /// to be a NOP, so a runtime with no wake source resumes the hart.
    pub fn resume_from_wfi(&mut self) {
        self.wfi = false;
    }

    /// Drop local translated code after a FENCE.I and publish the change so
    /// other harts invalidate their caches at the next interrupt poll.
    fn fence_i(&mut self) {
        if let Some(ctx) = &mut self.mttcg {
            let next = ctx
                .fence_epoch
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            ctx.last_fence_epoch = next;
        }
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
    }

    /// A remote FENCE.I bumps the shared epoch; drop this hart's cached blocks
    /// when the epoch changed since the last interrupt poll.
    fn maybe_invalidate_remote_code(&mut self) {
        let current = match &self.mttcg {
            Some(ctx) => ctx.fence_epoch.load(Ordering::Acquire),
            None => return,
        };
        let stale = match &self.mttcg {
            Some(ctx) => current != ctx.last_fence_epoch,
            None => false,
        };
        if !stale {
            return;
        }
        if let Some(ctx) = &mut self.mttcg {
            ctx.last_fence_epoch = current;
        }
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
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
    fn enter_priv(&mut self, mode: u8) {
        if mode != self.priv_mode {
            self.priv_mode = mode;
            self.tlb.flush();
            self.flush_fast_tlb();
        }
    }

    pub fn set_dram_direct(&mut self, ptr: *mut u8, base: u64, size: u64) {
        self.dram_host_ptr = Some((ptr, base, size));
    }

    /// 连接一条本地中断输入线。未连接的线不参与 `mip` 同步。
    pub fn set_irq_line(&mut self, line: RiscvIrqLine, src: Arc<dyn IrqLineSource>) {
        self.irq_lines[line as usize] = Some(src);
    }

    fn sync_irq_lines(&mut self) {
        let msoft = self.irq_lines[RiscvIrqLine::MSoft as usize]
            .as_ref()
            .map(|l| l.is_asserted());
        let mtimer = self.irq_lines[RiscvIrqLine::MTimer as usize]
            .as_ref()
            .map(|l| l.is_asserted());
        let mext = self.irq_lines[RiscvIrqLine::MExt as usize]
            .as_ref()
            .map(|l| l.is_asserted());
        let sext = self.irq_lines[RiscvIrqLine::SExt as usize]
            .as_ref()
            .map(|l| l.is_asserted());
        let ssoft = self.irq_lines[RiscvIrqLine::SSoft as usize]
            .as_ref()
            .map(|l| l.is_asserted());
        let stimer = self.irq_lines[RiscvIrqLine::STimer as usize]
            .as_ref()
            .map(|l| l.is_asserted());

        Self::apply_mip_bit(&mut self.csr.mip, csr::MIP_MSIP, msoft);
        Self::apply_mip_bit(&mut self.csr.mip, csr::MIP_MTIP, mtimer);
        Self::apply_mip_bit(&mut self.csr.mip, csr::MIP_MEIP, mext);
        Self::apply_mip_bit(&mut self.csr.mip, csr::MIP_SEIP, sext);

        // Supervisor lines from the K230 CLINT extension (`sip`/`stimecmp`
        // windows). Unlike the M-mode bits above, these share mip bits with
        // M-mode software latches (OpenSBI injects STIP for SBI timers), so
        // only clear a bit that this line itself raised.
        if let Some(asserted) = ssoft {
            if asserted {
                self.csr.mip |= csr::MIP_SSIP;
                self.ssip_line_owned = true;
            } else if self.ssip_line_owned {
                self.csr.mip &= !csr::MIP_SSIP;
                self.ssip_line_owned = false;
            }
        }

        // Sstc: stimecmp is compared against the time CSR (we model time
        // as insn_count). OpenSBI uses this path when it detects SSTC,
        // instead of programming the CLINT and injecting STIP in software.
        if self.csr.sstc_active {
            let stip = self.time() >= self.csr.stimecmp;
            Self::apply_mip_bit(&mut self.csr.mip, csr::MIP_STIP, Some(stip));
        } else if let Some(asserted) = stimer {
            if asserted {
                self.csr.mip |= csr::MIP_STIP;
                self.stip_line_owned = true;
            } else if self.stip_line_owned {
                self.csr.mip &= !csr::MIP_STIP;
                self.stip_line_owned = false;
            }
        }
    }

    fn apply_mip_bit(mip: &mut u64, bit: u64, state: Option<bool>) {
        match state {
            Some(true) => *mip |= bit,
            Some(false) => *mip &= !bit,
            None => {}
        }
    }

    fn flush_fast_tlb(&mut self) {
        for e in self.read_fast_tlb.iter_mut() {
            e.tag = u64::MAX;
        }
        for e in self.write_fast_tlb.iter_mut() {
            e.tag = u64::MAX;
        }
    }

    // ── Physical memory access (no MMU translation) ───────────

    pub fn phys_read(&self, addr: u64, size: usize) -> u64 {
        match &self.backend {
            MemBackend::Flat {
                memory, uart_addr, ..
            } => {
                if *uart_addr != 0 && addr == *uart_addr + 5 {
                    return 0x60;
                }
                let mem_end = self.mem_base + memory.len() as u64;
                if addr >= self.mem_base && addr < mem_end {
                    let off = (addr - self.mem_base) as usize;
                    let end = (off + size).min(memory.len());
                    let mut val = 0u64;
                    for i in 0..(end - off) {
                        val |= (memory[off + i] as u64) << (i * 8);
                    }
                    val
                } else {
                    0
                }
            }
            MemBackend::Bus { bus } => {
                let access_size = match size {
                    1 => MemAccessSize::U8,
                    2 => MemAccessSize::U16,
                    4 => MemAccessSize::U32,
                    8 => MemAccessSize::U64,
                    _ => MemAccessSize::U8,
                };
                match bus.read(
                    addr,
                    access_size,
                    self.initiator,
                    access_world(self.priv_mode),
                ) {
                    Ok(value) => value,
                    Err(_) => {
                        tracing::trace!(
                            target: trace_cat::MMIO,
                            addr = format_args!("0x{addr:X}"),
                            size,
                            "unmapped read"
                        );
                        0
                    }
                }
            }
        }
    }

    pub fn phys_write(&mut self, addr: u64, size: usize, val: u64) {
        match &mut self.backend {
            MemBackend::Flat {
                memory,
                uart_output,
                uart_addr,
            } => {
                if *uart_addr != 0 && addr == *uart_addr {
                    uart_output.push(val as u8);
                    return;
                }
                let mem_end = self.mem_base + memory.len() as u64;
                if addr >= self.mem_base && addr < mem_end {
                    let off = (addr - self.mem_base) as usize;
                    let end = (off + size).min(memory.len());
                    for i in 0..(end - off) {
                        memory[off + i] = (val >> (i * 8)) as u8;
                    }
                }
            }
            MemBackend::Bus { bus } => {
                let access_size = match size {
                    1 => MemAccessSize::U8,
                    2 => MemAccessSize::U16,
                    4 => MemAccessSize::U32,
                    8 => MemAccessSize::U64,
                    _ => MemAccessSize::U8,
                };
                if bus
                    .write(
                        addr,
                        access_size,
                        val,
                        self.initiator,
                        access_world(self.priv_mode),
                    )
                    .is_err()
                {
                    tracing::trace!(
                        target: trace_cat::MMIO,
                        addr = format_args!("0x{addr:X}"),
                        size,
                        val = format_args!("0x{val:X}"),
                        "unmapped write"
                    );
                }
            }
        }
    }

    // ── Atomic physical memory access (MTTCG AMO/LR/SC) ───────

    fn phys_atomic_load(&self, addr: u64, size: MemAccessSize) -> u64 {
        match &self.backend {
            MemBackend::Flat { .. } => self.phys_read(addr, size as usize),
            MemBackend::Bus { bus } => bus
                .atomic_load(addr, size, self.initiator, access_world(self.priv_mode))
                .unwrap_or(0),
        }
    }

    fn phys_atomic_rmw(&mut self, addr: u64, size: MemAccessSize, op: AtomicOp, src: u64) -> u64 {
        if let MemBackend::Bus { bus } = &self.backend {
            return bus
                .atomic_rmw(
                    addr,
                    size,
                    op,
                    src,
                    self.initiator,
                    access_world(self.priv_mode),
                )
                .unwrap_or(0);
        }
        let old = self.phys_read(addr, size as usize);
        let new = apply_atomic_op(old, src, size, op);
        self.phys_write(addr, size as usize, new);
        old
    }

    fn phys_atomic_cas(&mut self, addr: u64, size: MemAccessSize, expected: u64, new: u64) -> u64 {
        if let MemBackend::Bus { bus } = &self.backend {
            return bus
                .atomic_cas(
                    addr,
                    size,
                    expected,
                    new,
                    self.initiator,
                    access_world(self.priv_mode),
                )
                .unwrap_or(0);
        }
        let old = self.phys_read(addr, size as usize);
        if old == (expected & access_mask(size)) {
            self.phys_write(addr, size as usize, new);
        }
        old
    }

    // ── Virtual → Physical translation ────────────────────────

    /// Privilege level used for a data access. `mstatus.MPRV` makes M-mode
    /// perform loads and stores as the mode recorded in `MPP`.
    fn effective_priv(&self, access: mmu::AccessType) -> u8 {
        if !matches!(access, mmu::AccessType::Fetch)
            && self.priv_mode == csr::PRV_M
            && self.csr.mstatus & csr::MSTATUS_MPRV != 0
        {
            ((self.csr.mstatus & csr::MSTATUS_MPP_MASK) >> 11) as u8
        } else {
            self.priv_mode
        }
    }

    /// Implementation-specific PTE attribute bits (T-Head C908 uses 59-63).
    fn pte_attr_mask(&self) -> u64 {
        match self.cpu_type {
            RiscvCpuType::THeadC908 | RiscvCpuType::THeadC908Full | RiscvCpuType::THeadC908V => {
                0x1F << 59
            }
            _ => 0,
        }
    }

    fn translate_walk(
        &self,
        va: u64,
        access: mmu::AccessType,
        priv_mode: u8,
    ) -> Result<(u64, u8), mmu::PageFault> {
        mmu::translate_sv39_perms(
            va,
            self.csr.satp,
            access,
            priv_mode,
            self.csr.mstatus,
            self.pte_attr_mask(),
            &|addr| self.phys_read(addr, 8),
        )
    }

    /// Translate a virtual address and enforce PMP on the resulting
    /// physical range.
    fn translate(
        &mut self,
        va: u64,
        access: mmu::AccessType,
        size: u64,
    ) -> Result<u64, mmu::PageFault> {
        let priv_mode = self.effective_priv(access);
        let mode = (self.csr.satp >> 60) & 0xF;
        let pa = if mode == 0 || priv_mode == csr::PRV_M {
            va
        } else if let Some(pa) = self.tlb.lookup(va, access, priv_mode, self.csr.mstatus) {
            pa
        } else {
            let (pa, page_perm) = self.translate_walk(va, access, priv_mode)?;
            self.tlb.fill(va, pa, access, page_perm);
            pa
        };
        if !pmp::check(&self.csr, priv_mode, pa, size, access) {
            return Err(mmu::PageFault::access_fault(access, va));
        }
        Ok(pa)
    }

    /// Translate an access into one or two page-bounded physical segments,
    /// validating translation and PMP for every segment before any data
    /// access occurs.
    pub(super) fn translate_segments(
        &mut self,
        va: u64,
        access: mmu::AccessType,
        size: u64,
    ) -> Result<AccessSegments, mmu::PageFault> {
        let mut segments = AccessSegments::new();
        if size == 0 {
            return Ok(segments);
        }
        let page_size = mmu::PAGESIZE;
        let offset = va & (page_size - 1);
        let first_len = size.min(page_size - offset);
        let first_pa = self.translate(va, access, first_len)?;
        segments.push(AccessSegment {
            pa: first_pa,
            len: first_len,
        });
        let remaining = size - first_len;
        if remaining > 0 {
            let second_va = va.wrapping_add(first_len);
            let second_pa = self.translate(second_va, access, remaining)?;
            segments.push(AccessSegment {
                pa: second_pa,
                len: remaining,
            });
        }
        Ok(segments)
    }

    fn read_physical_segment(&self, mut pa: u64, mut len: u64) -> u64 {
        let mut value = 0u64;
        let mut shift = 0u32;
        while len > 0 {
            let chunk = if len >= 8 {
                8
            } else if len >= 4 {
                4
            } else if len >= 2 {
                2
            } else {
                1
            };
            let mask = if chunk == 8 {
                u64::MAX
            } else {
                (1u64 << (chunk * 8)) - 1
            };
            let part = self.phys_read(pa, chunk as usize) & mask;
            value |= part.wrapping_shl(shift);
            pa = pa.wrapping_add(chunk);
            len -= chunk;
            if len == 0 {
                break;
            }
            shift += (chunk * 8) as u32;
        }
        value
    }

    fn write_physical_segment(&mut self, mut pa: u64, mut len: u64, mut value: u64) {
        while len > 0 {
            let chunk = if len >= 8 {
                8
            } else if len >= 4 {
                4
            } else if len >= 2 {
                2
            } else {
                1
            };
            self.phys_write(pa, chunk as usize, value);
            pa = pa.wrapping_add(chunk);
            len -= chunk;
            if len == 0 {
                break;
            }
            value >>= (chunk * 8) as u32;
        }
    }

    pub(super) fn read_segments(&self, segments: &AccessSegments) -> u64 {
        let mut value = 0u64;
        let mut shift = 0u32;
        for segment in segments.iter() {
            let part = self.read_physical_segment(segment.pa, segment.len);
            value |= part.wrapping_shl(shift);
            shift += (segment.len * 8) as u32;
        }
        value
    }

    pub(super) fn write_segments(&mut self, segments: &AccessSegments, value: u64) {
        let mut shift = 0u32;
        for segment in segments.iter() {
            let part = if shift >= 64 {
                0
            } else {
                value.wrapping_shr(shift)
            };
            self.write_physical_segment(segment.pa, segment.len, part);
            shift += (segment.len * 8) as u32;
        }
    }

    pub(super) fn load_translated(&mut self, va: u64, size: usize) -> Result<u64, mmu::PageFault> {
        let segments = self.translate_segments(va, mmu::AccessType::Load, size as u64)?;
        Ok(self.read_segments(&segments))
    }

    pub(super) fn store_translated(
        &mut self,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), mmu::PageFault> {
        let segments = self.translate_segments(va, mmu::AccessType::Store, size as u64)?;
        self.write_segments(&segments, value);
        Ok(())
    }

    // ── Trap handling ─────────────────────────────────────────

    fn take_trap(&mut self, cause: u64, tval: u64) {
        // Any trap wakes a hart parked in WFI.
        self.wfi = false;
        let delegated = self.priv_mode <= csr::PRV_S && self.csr.is_delegated(cause);

        let is_interrupt = cause & (1u64 << 63) != 0;
        let kind = if is_interrupt {
            "interrupt"
        } else {
            "exception"
        };
        let to = if delegated { "S" } else { "M" };
        tracing::trace!(
            target: trace_cat::INT,
            step = self.insn_count,
            hart = self.csr.mhartid,
            kind = %kind,
            cause = format_args!("0x{:X}", cause),
            epc = format_args!("0x{:X}", self.pc),
            tval = format_args!("0x{:X}", tval),
            from = %priv_name(self.priv_mode),
            to = %to,
            "trap"
        );

        if delegated {
            let target = self.csr.trap_enter_s(self.pc, cause, tval, self.priv_mode);
            if target == 0 {
                self.halted = true;
            } else {
                self.pc = target;
                self.enter_priv(csr::PRV_S);
            }
        } else {
            let target = self.csr.trap_enter_m(self.pc, cause, tval, self.priv_mode);
            if target == 0 {
                self.halted = true;
            } else {
                self.pc = target;
                self.enter_priv(csr::PRV_M);
            }
        }
    }

    fn check_interrupt(&mut self) -> bool {
        self.sync_irq_lines();
        if let Some(cause) = self.csr.pending_interrupt(self.priv_mode) {
            self.take_trap(csr::MCAUSE_INTERRUPT | cause, 0);
            true
        } else {
            false
        }
    }

    fn trace_trap_return(&self, kind: &str, target: u64, mode: u8) {
        tracing::trace!(
            target: trace_cat::INT,
            hart = self.csr.mhartid,
            kind = %kind,
            target = format_args!("0x{:X}", target),
            from = %priv_name(self.priv_mode),
            to = %priv_name(mode),
            "trap return"
        );
    }

    // ── JIT helpers ────────────────────────────────────────────

    fn fill_fast_tlb(
        tlb: &mut [FastTlbEntry; FAST_TLB_SIZE],
        va: u64,
        pa: u64,
        dram: Option<(*mut u8, u64, u64)>,
    ) {
        if let Some((host_ptr, base, dram_size)) = dram {
            if pa >= base && pa < base + dram_size {
                let va_page = va >> 12;
                let idx = (va_page as usize) & (FAST_TLB_SIZE - 1);
                let addend = (host_ptr as u64)
                    .wrapping_sub(base)
                    .wrapping_add(pa & !0xFFF)
                    .wrapping_sub(va & !0xFFF);
                tlb[idx] = FastTlbEntry {
                    tag: va_page,
                    addend,
                };
            }
        }
    }

    fn jit_load(cpu_ptr: *mut u8, va: u64, size: usize, fault_out: *mut u64) -> u64 {
        // SAFETY: `cpu_ptr` is the pointer the host passed into the JIT
        // helper context (`&mut RiscvCpu` in `execute`), alive for the block
        // execution; `fault_out` is the host-owned fault slot.
        let cpu = unsafe { &mut *(cpu_ptr as *mut RiscvCpu) };
        cpu.slow_loads += 1;
        let segments = match cpu.translate_segments(va, mmu::AccessType::Load, size as u64) {
            Ok(segments) => segments,
            Err(f) => {
                cpu.jit_fault = Some((f.cause, f.tval));
                // SAFETY: `fault_out` is the host-owned fault slot (see the
                // jit_load/jit_store pointer contract).
                unsafe {
                    *fault_out = 1;
                }
                return 0;
            }
        };
        let value = cpu.read_segments(&segments);
        if segments.len() == 1 {
            if let Some(pa) = segments.first_pa() {
                Self::fill_fast_tlb(&mut cpu.read_fast_tlb, va, pa, cpu.dram_host_ptr);
            }
        }
        value
    }

    fn jit_store(cpu_ptr: *mut u8, va: u64, size: usize, val: u64, fault_out: *mut u64) -> u64 {
        // SAFETY: same pointer contract as `jit_load`.
        let cpu = unsafe { &mut *(cpu_ptr as *mut RiscvCpu) };
        cpu.slow_stores += 1;
        let segments = match cpu.translate_segments(va, mmu::AccessType::Store, size as u64) {
            Ok(segments) => segments,
            Err(f) => {
                cpu.jit_fault = Some((f.cause, f.tval));
                // SAFETY: `fault_out` is the host-owned fault slot (see the
                // jit_load/jit_store pointer contract).
                unsafe {
                    *fault_out = 1;
                }
                return 1;
            }
        };
        cpu.write_segments(&segments, val);
        if segments.len() == 1 {
            if let Some(pa) = segments.first_pa() {
                Self::fill_fast_tlb(&mut cpu.write_fast_tlb, va, pa, cpu.dram_host_ptr);
            }
        }
        0
    }

    fn jit_cbo_zero(cpu_ptr: *mut u8, base: u64, fault_out: *mut u64) -> u64 {
        let cpu = unsafe { &mut *(cpu_ptr as *mut RiscvCpu) };
        let base = base & !0x3F;
        for offset in (0..64).step_by(8) {
            let va = base + offset;
            let pa = match cpu.translate(va, mmu::AccessType::Store, 8) {
                Ok(pa) => pa,
                Err(f) => {
                    cpu.jit_fault = Some((f.cause, f.tval));
                    unsafe {
                        *fault_out = 1;
                    }
                    return 1;
                }
            };
            cpu.phys_write(pa, 8, 0);
        }
        0
    }

    fn jit_step(&mut self) -> bool {
        let jit = match self.jit.as_mut() {
            Some(j) => j as *mut JitEngine,
            None => return false,
        };

        if self.dram_host_ptr.is_none() {
            if let MemBackend::Flat { memory, .. } = &self.backend {
                self.dram_host_ptr = Some((
                    memory.as_ptr() as *mut u8,
                    self.mem_base,
                    memory.len() as u64,
                ));
            }
        }

        let mut state = JitCpuState {
            regs: self.regs,
            pc: self.pc,
            exit_reason: 0,
            exit_pc: 0,
            _pad: 0,
            insn_count: 0,
            raw_insn: 0,
            fregs: self.fregs.as_mut_ptr(),
            fcsr: self.csr.fcsr as u64,
            fp_dirty: 0,
            fs: self.csr.mstatus & csr::MSTATUS_FS_MASK,
        };

        let self_ptr = self as *mut RiscvCpu as *mut u8;
        let read_tlb_ptr = self.read_fast_tlb.as_mut_ptr();
        let write_tlb_ptr = self.write_fast_tlb.as_mut_ptr();
        let mut helper_ctx = HelperContext {
            cpu_ptr: self_ptr,
            load_fn: Self::jit_load,
            store_fn: Self::jit_store,
            read_tlb: read_tlb_ptr,
            write_tlb: write_tlb_ptr,
            fault: 0,
            cbo_zero_fn: Self::jit_cbo_zero,
        };
        self.jit_fault = None;

        let priv_mode = self.priv_mode;
        let satp = self.csr.satp;

        let fetch_fn = |pc: u64| -> Result<u64, (u64, u64)> {
            let cpu = unsafe { &mut *(self_ptr as *mut RiscvCpu) };
            let pa = match cpu.translate(pc, mmu::AccessType::Fetch, 2) {
                Ok(pa) => pa,
                Err(fault) => return Err((fault.cause, fault.tval)),
            };
            let lo = cpu.phys_read(pa, 2) as u16;
            if lo & 0x3 != 0x3 {
                Ok(lo as u64)
            } else {
                // A 32-bit instruction crossing a page boundary needs its own
                // translation for the second halfword; physical pages are not
                // guaranteed to be contiguous.
                let hi_pa = if pc & 0xfff == 0xffe {
                    match cpu.translate(pc + 2, mmu::AccessType::Fetch, 2) {
                        Ok(hi_pa) => hi_pa,
                        Err(fault) => return Err((fault.cause, fault.tval)),
                    }
                } else {
                    pa + 2
                };
                let mode = cpu.effective_priv(mmu::AccessType::Fetch);
                if !pmp::check(&cpu.csr, mode, pa, 2, mmu::AccessType::Fetch)
                    || !pmp::check(&cpu.csr, mode, hi_pa, 2, mmu::AccessType::Fetch)
                {
                    return Err((1, pc));
                }
                let hi = cpu.phys_read(hi_pa, 2) as u16;
                Ok(((hi as u64) << 16) | lo as u64)
            }
        };

        let jit = unsafe { &mut *jit };
        let ok = jit.execute(&mut state, &mut helper_ctx, priv_mode, satp, &fetch_fn);
        if !ok {
            return false;
        }

        // FP registers were updated in place through `state.fregs`; the
        // control/status register travels by value.
        self.csr.fcsr = state.fcsr as u32;
        if state.fp_dirty != 0 {
            self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
            // Translation blocks leave round-to-nearest set per operation; a
            // stray host flag (from min/max/compare) must not leak.
            fp::reset_host();
        }
        self.regs = state.regs;
        self.regs[0] = 0;
        self.insn_count += state.insn_count;

        match state.exit_reason {
            3 => {
                // BLOCK_END: normal exit, pc already set
                self.pc = state.pc;
            }
            1 => {
                // ECALL
                self.pc = state.exit_pc;
                let cause = match self.priv_mode {
                    0 => 8,
                    1 => 9,
                    3 => 11,
                    _ => 8,
                };
                self.take_trap(cause, 0);
            }
            2 => {
                // TRAP (unknown instruction): re-fetch the encoding so the
                // illegal-instruction trap reports mtval the same way the
                // interpreter does.
                self.pc = state.exit_pc;
                if let Some(raw) = self.fetch_raw_insn() {
                    self.cur_raw = raw;
                }
                self.illegal_insn();
            }
            4 => {
                // CSR — fall back to interpreter for this instruction
                self.pc = state.exit_pc;
                self.step_one_interp();
            }
            5 => {
                // MRET
                self.pc = state.exit_pc;
                self.insn_count += 1;
                if self.priv_mode != csr::PRV_M {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    let (pc, mode) = self.csr.mret();
                    self.trace_trap_return("mret", pc, mode);
                    self.pc = pc;
                    self.enter_priv(mode);
                }
            }
            6 => {
                // SRET
                self.pc = state.exit_pc;
                self.insn_count += 1;
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TSR != 0)
                {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    let (pc, mode) = self.csr.sret();
                    self.trace_trap_return("sret", pc, mode);
                    self.pc = pc;
                    self.enter_priv(mode);
                }
            }
            7 => {
                // WFI
                self.pc = state.exit_pc;
                self.insn_count += 1;
                if self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TW != 0 {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    self.wfi = true;
                    self.wfi_pulse = true;
                    self.pc += 4; // WFI is always 4 bytes
                }
            }
            8 => {
                // SFENCE — flush translation caches only. Translated blocks do
                // not embed translations (they use the runtime TLB), so the
                // native code stays valid; instruction-memory changes are
                // handled by FENCE.I instead.
                self.pc = state.exit_pc;
                self.insn_count += 1;
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TVM != 0)
                {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    self.pc += 4;
                    self.sfence_count += 1;
                    self.tlb.flush();
                    self.flush_fast_tlb();
                }
            }
            9 => {
                // AMO — fall back to interpreter
                self.pc = state.exit_pc;
                self.step_one_interp();
            }
            10 => {
                // FENCE.I
                self.pc = state.exit_pc;
                self.pc += 4;
                self.insn_count += 1;
                self.fence_i();
            }
            11 => {
                // EBREAK
                self.pc = state.exit_pc;
                self.take_trap(3, self.pc);
            }
            12 => {
                // JIT data-access fault: re-deliver the pending page fault
                // (epc is the faulting instruction, set by the block exit).
                self.pc = state.exit_pc;
                if let Some((cause, tval)) = self.jit_fault.take() {
                    self.take_trap(cause, tval);
                }
            }
            13 => {
                // FENCE — emitted as an exit only in MTTCG mode so the guest
                // barrier becomes a host SeqCst fence.
                self.pc = state.exit_pc;
                self.insn_count += 1;
                self.pc += 4;
                std::sync::atomic::fence(Ordering::SeqCst);
            }
            _ => {
                self.pc = state.pc;
            }
        }

        true
    }

    /// Re-fetch the instruction word at `self.pc` without taking traps.
    /// Used when translated code exits with an illegal-instruction trap so
    /// `mtval` carries the faulting encoding exactly as the interpreter does.
    fn fetch_raw_insn(&mut self) -> Option<u32> {
        let pa = self.translate(self.pc, mmu::AccessType::Fetch, 2).ok()?;
        let half = self.phys_read(pa, 2) as u16;
        if half & 0x3 != 0x3 {
            return Some(half as u32);
        }
        let hi_pa = if self.pc & 0xfff == 0xffe {
            self.translate(self.pc + 2, mmu::AccessType::Fetch, 2)
                .ok()?
        } else {
            pa + 2
        };
        Some(((self.phys_read(hi_pa, 2) as u32) << 16) | half as u32)
    }

    fn step_one_interp(&mut self) {
        let fetch_pa = match self.translate(self.pc, mmu::AccessType::Fetch, 2) {
            Ok(pa) => pa,
            Err(fault) => {
                self.take_trap(fault.cause, fault.tval);
                return;
            }
        };

        let half = self.phys_read(fetch_pa, 2) as u16;

        let (raw_insn, insn) = if half & 0x3 != 0x3 {
            if !self.cpu_type.has_compressed() {
                self.cur_raw = half as u32;
                self.illegal_insn();
                return;
            }
            self.insn_size = 2;
            (half as u32, decode_compressed(half))
        } else {
            self.insn_size = 4;
            let mode = self.effective_priv(mmu::AccessType::Fetch);
            // A 32-bit instruction crossing a page boundary needs its own
            // translation for the second halfword; physical pages are not
            // guaranteed to be contiguous.
            let hi_pa = if self.pc & 0xfff == 0xffe {
                match self.translate(self.pc + 2, mmu::AccessType::Fetch, 2) {
                    Ok(pa) => pa,
                    Err(fault) => {
                        self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                }
            } else {
                fetch_pa + 2
            };
            if !pmp::check(&self.csr, mode, fetch_pa, 2, mmu::AccessType::Fetch)
                || !pmp::check(&self.csr, mode, hi_pa, 2, mmu::AccessType::Fetch)
            {
                self.take_trap(1, self.pc);
                return;
            }
            let raw = (self.phys_read(hi_pa, 2) as u32) << 16 | half as u32;
            (raw, decode(raw))
        };

        self.cur_raw = raw_insn;
        tracing::trace!(
            target: trace_cat::EXEC,
            step = self.insn_count,
            hart = self.csr.mhartid,
            pc = format_args!("0x{:08X}", self.pc),
            priv = %priv_name(self.priv_mode),
            insn = format_args!("0x{:08X}", raw_insn),
            decoded = ?insn,
            "exec"
        );

        self.execute(insn);
        self.regs[0] = 0;
        self.insn_count += 1;

        if tracing::enabled!(target: trace_cat::CPU, tracing::Level::TRACE) {
            use std::fmt::Write as _;
            let mut regs = String::with_capacity(32 * 18);
            for (idx, value) in self.regs.iter().enumerate().skip(1) {
                if idx > 1 {
                    regs.push(' ');
                }
                let _ = write!(regs, "x{idx}=0x{value:016X}");
            }
            tracing::trace!(
                target: trace_cat::CPU,
                step = self.insn_count,
                hart = self.csr.mhartid,
                pc = format_args!("0x{:08X}", self.pc),
                priv = %priv_name(self.priv_mode),
                regs = %regs,
                "cpu"
            );
        }
    }

    // ── Execute ───────────────────────────────────────────────

    fn set_rd(&mut self, rd: u8, val: u64) {
        if rd != 0 {
            self.regs[rd as usize] = val;
        }
    }

    /// Illegal-instruction trap carrying the faulting instruction bits in
    /// `stval`/`mtval` (required by the RT-Smart lazy vector-enable handler).
    fn illegal_insn(&mut self) {
        let raw = self.cur_raw;
        // A vector trap while VS is Off is the kernel's lazy-enable signal,
        // not a coverage gap; the retry (with VS on) is the one that counts.
        if matches!(raw & 0x7f, 0x07 | 0x27 | 0x57) && self.csr.mstatus & csr::MSTATUS_VS_MASK != 0
        {
            rvv_census::record_trap(raw, self.pc);
        }
        self.take_trap(2, raw as u64);
    }

    // ── Floating-point helpers ────────────────────────────────

    // ── T-Head XThead vendor instructions ─────────────────────

    // ── Vector extension (RVV 1.0 subset, VLEN = 128) ─────────

    /// Bytes per vector register.
    const VREG_BYTES: u64 = csr::VLEN_BITS / 8;
}

impl Drop for RiscvCpu {
    fn drop(&mut self) {
        if std::env::var_os("RHETSIM_JIT_STATS").is_none() {
            return;
        }
        let (compiles, executions, invalidations) =
            self.jit.as_ref().map(|j| j.stats()).unwrap_or((0, 0, 0));
        let compile_ns = self
            .jit
            .as_ref()
            .map(|jit| jit.compile_time_ns())
            .unwrap_or(0);
        let (fast_hits, fast_misses) = self
            .jit
            .as_ref()
            .map(|jit| jit.cache_stats())
            .unwrap_or((0, 0));
        let hot_threshold = self
            .jit
            .as_ref()
            .map(|jit| jit.hot_threshold())
            .unwrap_or(0);
        let tier_skips = self.jit.as_ref().map(|jit| jit.tier_skips()).unwrap_or(0);
        eprintln!(
            "jit-stats hart={} execs={} compiles={} invalidations={} \
             compile_ms={:.1} avg_compile_us={:.1} fast_hits={} fast_misses={} \
             hot={} tier_skips={} slow_loads={} slow_stores={} sfence={} satp={}",
            self.csr.mhartid,
            executions,
            compiles,
            invalidations,
            compile_ns as f64 / 1_000_000.0,
            compile_ns as f64 / compiles.max(1) as f64 / 1_000.0,
            fast_hits,
            fast_misses,
            hot_threshold,
            tier_skips,
            self.slow_loads,
            self.slow_stores,
            self.sfence_count,
            self.satp_writes
        );
    }
}

impl RiscvCpu {
    /// Wire the per-hart interrupt lines and the shared time source from the
    /// domain's timer/interrupt controllers through the foundation contract.
    /// Wire the per-hart interrupt lines and the shared time source from the
    /// domain's timer/interrupt controllers through the foundation contract.
    ///
    /// The unit being realized is skipped: the realizer already holds its
    /// registry lock while calling `realize`, and `Mutex` is not reentrant.
    /// Guest-address to memory-offset conversion for asset materialization.
    fn mem_offset(&self, addr: u64, label: &str) -> OmniResult<u64> {
        addr.checked_sub(self.mem_base).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "RISC-V CPU '{}': {} address 0x{addr:x} is below mem_base 0x{:x}",
                self.id.as_str(),
                label,
                self.mem_base
            ))
        })
    }

    /// Load a raw or ELF image at `addr`; returns `(entry, is_elf)`.
    fn load_image_bytes(&mut self, data: &[u8], addr: u64) -> OmniResult<(u64, bool)> {
        if data.len() >= 4 && &data[..4] == b"\x7fELF" {
            let elf = Elf::parse(data).map_err(|error| {
                OmniError::InvalidConfig(format!(
                    "RISC-V CPU '{}': parse firmware ELF: {error}",
                    self.id.as_str()
                ))
            })?;
            for phdr in &elf.program_headers {
                if phdr.p_type != PT_LOAD {
                    continue;
                }
                if phdr.p_filesz > phdr.p_memsz {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF PT_LOAD filesz {} exceeds memsz {}",
                        self.id.as_str(),
                        phdr.p_filesz,
                        phdr.p_memsz
                    )));
                }
                if phdr.p_memsz == 0 {
                    continue;
                }
                let file_offset = usize::try_from(phdr.p_offset).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF segment offset does not fit host usize",
                        self.id.as_str()
                    ))
                })?;
                let file_size = usize::try_from(phdr.p_filesz).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF segment filesz does not fit host usize",
                        self.id.as_str()
                    ))
                })?;
                let file_end = file_offset.checked_add(file_size).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF segment offset overflows",
                        self.id.as_str()
                    ))
                })?;
                if file_end > data.len() {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF PT_LOAD segment exceeds file size",
                        self.id.as_str()
                    )));
                }
                let offset = self.mem_offset(phdr.p_vaddr, "ELF segment")?;
                self.validate_load_range(offset, phdr.p_memsz)?;
                if phdr.p_filesz > 0 {
                    self.load_binary(&data[file_offset..file_end], offset)?;
                }
                let bss_len = phdr.p_memsz - phdr.p_filesz;
                if bss_len > 0 {
                    let bss_offset = offset.checked_add(phdr.p_filesz).ok_or_else(|| {
                        OmniError::InvalidConfig(format!(
                            "RISC-V CPU '{}': ELF BSS offset overflows",
                            self.id.as_str()
                        ))
                    })?;
                    self.fill_zero(bss_offset, bss_len)?;
                }
            }
            Ok((elf.entry, true))
        } else {
            let offset = self.mem_offset(addr, "firmware")?;
            self.load_binary(data, offset)?;
            Ok((addr, false))
        }
    }

    fn wire_hart_providers(&mut self, ctx: &RealizeCtx<'_>, hart: u32) {
        let own = ctx.registry.get(self.id());
        // Collect providers and timers in one pass, never locking this unit
        // itself (its lock is held by the realize pass).
        let mut providers: Vec<Arc<dyn IrqProvider>> = Vec::new();
        let mut timers: Vec<Arc<dyn TimerSource>> = Vec::new();
        for unit in ctx.registry.all_units() {
            if own
                .as_ref()
                .is_some_and(|own_arc| Arc::ptr_eq(own_arc, &unit))
            {
                continue;
            }
            let guard = unit.lock_or_recover();
            if let Some(provider) = guard.as_irq_provider() {
                providers.push(provider);
            }
            if let Some(timer) = guard.as_timer_source() {
                timers.push(timer);
            }
        }
        providers.extend(ctx.shared_providers.iter().cloned());
        timers.extend(ctx.shared_timers.iter().cloned());

        let line = |providers: &[Arc<dyn IrqProvider>], id: &str| {
            providers
                .iter()
                .find_map(|provider| provider.line(hart, &IrqLineId(id.to_string())))
        };
        // Line names are the private protocol between this core and the
        // CLINT/PLIC-class providers; the platform never interprets them.
        if let Some(source) = line(&providers, "timer") {
            self.set_irq_line(RiscvIrqLine::MTimer, source);
        }
        if let Some(source) = line(&providers, "soft") {
            self.set_irq_line(RiscvIrqLine::MSoft, source);
        }
        if let Some(source) = line(&providers, "external") {
            self.set_irq_line(RiscvIrqLine::MExt, source);
        }
        if let Some(source) = line(&providers, "supervisor_soft") {
            self.set_irq_line(RiscvIrqLine::SSoft, source);
        }
        if let Some(source) = line(&providers, "supervisor_timer") {
            self.set_irq_line(RiscvIrqLine::STimer, source);
        }
        if let Some(source) = line(&providers, "supervisor_external") {
            self.set_irq_line(RiscvIrqLine::SExt, source);
        }
        if let Some(timer) = timers.first() {
            let timer = Arc::clone(timer);
            self.set_time_source(Arc::new(move || timer.time_ticks()));
        }
    }
}

impl BootProtocol for RiscvCpu {
    /// A RISC-V domain boots bare-metal firmware, optionally with a kernel
    /// image the firmware (OpenSBI) loads and a device tree blob. The
    /// protocol validates every declared asset, materializes it into this
    /// hart's memory view and records the entry PC and DTB address for the
    /// realize-time handoff.
    fn prepare_boot(&mut self, ctx: &BootContext) -> OmniResult<()> {
        let firmware = ctx.asset(AssetKind::FIRMWARE).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "RISC-V CPU '{}': boot requires a firmware asset",
                self.id.as_str()
            ))
        })?;
        for kind in [
            AssetKind::FIRMWARE,
            AssetKind::KERNEL,
            AssetKind::INITRD,
            AssetKind::DTB,
        ] {
            if let Some(asset) = ctx.asset(kind) {
                if asset.data.is_empty() {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': {} asset '{}' is empty",
                        self.id.as_str(),
                        kind,
                        asset.path.display()
                    )));
                }
            }
        }

        // Firmware (and the kernel image OpenSBI loads) may be raw or ELF;
        // the entry comes from the ELF header when present.
        let (entry, _) = self.load_image_bytes(&firmware.data, firmware.addr)?;
        if let Some(kernel) = ctx.asset(AssetKind::KERNEL) {
            let _ = self.load_image_bytes(&kernel.data, kernel.addr)?;
        }
        if let Some(dtb) = ctx.asset(AssetKind::DTB) {
            self.load_binary(&dtb.data, self.mem_offset(dtb.addr, "dtb")?)?;
            self.boot_dtb_addr = Some(dtb.addr);
        }
        if let Some(initrd) = ctx.asset(AssetKind::INITRD) {
            self.load_binary(&initrd.data, self.mem_offset(initrd.addr, "initrd")?)?;
        }
        self.boot_entry = Some(entry);
        Ok(())
    }

    fn load_aux_image(&mut self, data: &[u8], addr: u64) -> OmniResult<u64> {
        self.load_image_bytes(data, addr).map(|(entry, _)| entry)
    }
}

impl MachineCoreControl for RiscvCpu {
    fn set_jit_enabled(&mut self, enabled: bool) {
        RiscvCpu::set_jit_enabled(self, enabled);
    }

    fn set_direct_memory(&mut self, ptr: *mut u8, base: u64, size: u64) {
        self.set_dram_direct(ptr, base, size);
    }

    fn configure_boot_handoff(
        &mut self,
        hart_index: usize,
        aux_entry: Option<u64>,
        local_core_view: bool,
    ) -> OmniResult<()> {
        if local_core_view {
            self.set_hartid(0);
            self.set_reg(10, 0);
        }
        if let Some(entry) = aux_entry {
            if hart_index > 0 {
                self.set_reg(11, 0);
                self.set_pc(entry);
            }
        }
        Ok(())
    }

    fn entry_pc(&self) -> Option<u64> {
        Some(RiscvCpu::pc(self))
    }
}

impl Unit for RiscvCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-cpu-riscv"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        // The platform assigns executable-unit indices; use it as the guest
        // hart id and bus initiator.
        if let Some(hart) = ctx.hart_id {
            self.set_hartid(hart as u64);
            self.set_initiator(hart);
            self.wire_hart_providers(ctx, hart);
            // Architecture handoff recorded by prepare_boot.
            self.apply_boot_handoff(hart);
        }
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.regs = [0; 32];
        self.pc = self.mem_base;
        self.halted = false;
        self.insn_count = 0;
        self.wfi = false;
        self.wfi_pulse = false;
        self.idle_time = 0;
        self.csr.reset();
        self.reservation = None;
        self.priv_mode = csr::PRV_M;
        self.insn_size = 4;
        self.vregs = [[0; 2]; 32];
        self.cur_raw = 0;
        if let MemBackend::Flat { uart_output, .. } = &mut self.backend {
            uart_output.clear();
        }
        self.tlb.flush();
        self.flush_fast_tlb();
        self.jit_fault = None;
        self.suppress_instret = false;
        self.slow_loads = 0;
        self.slow_stores = 0;
        self.sfence_count = 0;
        self.satp_writes = 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }

    fn as_boot_protocol(&mut self) -> Option<&mut dyn BootProtocol> {
        Some(self)
    }

    fn as_machine_control(&mut self) -> Option<&mut dyn MachineCoreControl> {
        Some(self)
    }

    fn into_any(self: Box<Self>) -> Option<Box<dyn Any>> {
        Some(self)
    }

    fn into_mttcg_hart(
        self: Box<Self>,
        hart: usize,
        platform: std::sync::Arc<dyn rhetsim_kit::backend::mttcg::MttcgPlatform>,
    ) -> Option<Box<dyn rhetsim_kit::backend::mttcg::MttcgHart>> {
        Some(Box::new(crate::mttcg::RiscvMttcgHart::new(
            *self, hart, platform,
        )))
    }
}

impl ExecutionBackend for RiscvCpu {
    fn exec(&mut self, budget_ns: u64) -> OmniResult<u64> {
        let mut executed = 0u64;
        // Irq-line syncing is not free; a block only runs a handful of
        // instructions, so poll every 1024 instructions instead of per block.
        let mut next_irq_check = 0u64;
        while executed < budget_ns && !self.halted {
            if executed >= next_irq_check {
                self.maybe_invalidate_remote_code();
                self.check_interrupt();
                if self.halted {
                    break;
                }
                next_irq_check = executed + 1024;
            }

            let before = self.insn_count;
            let enter_pc = self.pc;
            let enter_priv = self.priv_mode;
            self.wfi_pulse = false;
            let used_jit = self.jit_step();
            if !used_jit {
                self.step_one_interp();
            }
            let ran = self.insn_count - before;
            // A write to minstret suppresses that instruction's own increment.
            let minstret_ran = if self.suppress_instret {
                self.suppress_instret = false;
                ran.saturating_sub(1)
            } else {
                ran
            };
            self.csr.advance_counters_split(ran, minstret_ran);
            if used_jit {
                tracing::trace!(
                    target: trace_cat::JIT,
                    hart = self.csr.mhartid,
                    pc = format_args!("0x{:08X}", enter_pc),
                    priv = %priv_name(enter_priv),
                    insns = ran,
                    next_pc = format_args!("0x{:08X}", self.pc),
                    "block"
                );
            }
            executed += ran.max(1);
            // Stop at the WFI boundary: the guest must not execute past WFI
            // (and disable interrupts again) before the wake event is taken.
            if self.wfi_pulse {
                break;
            }
        }
        Ok(executed)
    }

    fn reset(&mut self) -> OmniResult<()> {
        Unit::reset(self)
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn resume(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn save_state(&self) -> OmniResult<Vec<u8>> {
        let csr_data = self.csr.save();
        let mut state = Vec::with_capacity(32 * 8 + 8 + 1 + 1 + csr_data.len() + 32 * 8);
        for r in &self.regs {
            state.extend_from_slice(&r.to_le_bytes());
        }
        state.extend_from_slice(&self.pc.to_le_bytes());
        state.push(self.halted as u8);
        state.push(self.priv_mode);
        state.extend_from_slice(&csr_data);
        for r in &self.fregs {
            state.extend_from_slice(&r.to_le_bytes());
        }
        Ok(state)
    }

    fn load_state(&mut self, data: &[u8]) -> OmniResult<()> {
        let min_size = 32 * 8 + 8 + 1;
        if data.len() < min_size {
            return Err(OmniError::SnapshotError("riscv state too short".into()));
        }
        for (i, reg) in self.regs.iter_mut().enumerate() {
            let off = i * 8;
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[off..off + 8]);
            *reg = u64::from_le_bytes(buf);
        }
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&data[256..264]);
        self.pc = u64::from_le_bytes(buf);
        self.halted = data[264] != 0;
        if data.len() > 265 {
            self.priv_mode = data[265];
        }
        let csr_offset = 266;
        if data.len() >= csr_offset + CsrFile::state_size() {
            self.csr.load(&data[csr_offset..]);
        } else if data.len() >= min_size + 1 + 8 * 8 {
            // Legacy format
            self.csr.load(&data[min_size + 1..]);
        }

        let fp_offset = csr_offset + CsrFile::state_size();
        if data.len() >= fp_offset + 32 * 8 {
            for (i, reg) in self.fregs.iter_mut().enumerate() {
                let off = fp_offset + i * 8;
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&data[off..off + 8]);
                *reg = u64::from_le_bytes(buf);
            }
        }
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "rv64imac-interp"
    }
}
