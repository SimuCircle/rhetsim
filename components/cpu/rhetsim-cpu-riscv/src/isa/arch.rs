//! Architectural state and ISA-level trap/privilege transitions.

use crate::isa::csr::{self, CsrFile};
use crate::isa::mmu::{self, FastTlbEntry, Tlb, FAST_TLB_SIZE};
use crate::isa::profile::RiscvCpuType;
use crate::isa::rvv_census;
use std::cell::UnsafeCell;

/// Fast-TLB table shared with JIT-generated code through raw pointers.
///
/// Entries use `UnsafeCell` because generated code reads/writes the table
/// without going through Rust references. `RiscvCpu` mutates entries only
/// under `&mut self` or synchronously while executing a block on that same
/// hart; shared references never expose the entries.
pub(crate) struct FastTlb {
    entries: Box<[UnsafeCell<FastTlbEntry>; FAST_TLB_SIZE]>,
}

// SAFETY: the table is owned by one CPU and only mutated during exclusive
// execution (`&mut self`) or by generated code on the executing thread.
unsafe impl Send for FastTlb {}
// SAFETY: shared access is only used to read counters/state outside the
// table; no `&self` method exposes or mutates these entries concurrently.
unsafe impl Sync for FastTlb {}

impl FastTlb {
    fn new() -> Self {
        Self {
            entries: Box::new(std::array::from_fn(|_| {
                UnsafeCell::new(FastTlbEntry::invalid())
            })),
        }
    }

    fn iter(&self) -> impl Iterator<Item = &UnsafeCell<FastTlbEntry>> {
        self.entries.iter()
    }

    pub(crate) fn as_ptr(&self) -> *mut FastTlbEntry {
        self.entries.as_ptr() as *mut FastTlbEntry
    }

    pub(crate) fn entry_ptr(&self, index: usize) -> *mut FastTlbEntry {
        self.entries[index].get()
    }

    /// Host address for an interpreter direct-memory access whose virtual
    /// page is covered by a validated fast-TLB entry for `pa_page` and the
    /// current security world.
    pub(crate) fn direct_host_addr(&self, va: u64, secure: bool, pa_page: u64) -> Option<u64> {
        let va_page = va >> 12;
        let idx = (va_page as usize) & (FAST_TLB_SIZE - 1);
        // SAFETY: entries are interior-mutable storage written under &mut self
        // or by the single executing thread; read a copy atomically with
        // respect to this hart's execution.
        let entry = unsafe { std::ptr::read(self.entries[idx].get()) };
        if entry.tag != va_page || entry.aux != pa_page {
            return None;
        }
        if entry.flags & mmu::FAST_TLB_FLAG_PMP_PAGE == 0 {
            return None;
        }
        if (entry.flags & mmu::FAST_TLB_FLAG_WORLD_SECURE != 0) != secure {
            return None;
        }
        Some(entry.addend.wrapping_add(va))
    }
}

/// Number of entries in the interpreter fetch-translation cache.
const FETCH_CACHE_SIZE: usize = 256;

#[derive(Clone, Copy)]
struct FetchCacheEntry {
    tag: u64,
    addend: u64,
    generation: u64,
}

impl FetchCacheEntry {
    const fn empty() -> Self {
        Self {
            tag: u64::MAX,
            addend: 0,
            generation: 0,
        }
    }
}

/// Result of executing one instruction or taking a trap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// Continue executing the current instruction stream.
    Continue,
    /// A synchronous trap was delivered to the guest.
    Trap { cause: u64, tval: u64 },
    /// The hart executed WFI and is parked.
    Wfi,
    /// The hart halted (for example a trap with a zero handler address).
    Halt,
}

pub(crate) fn priv_name(mode: u8) -> &'static str {
    match mode {
        0 => "U",
        1 => "S",
        3 => "M",
        _ => "?",
    }
}

/// LR/SC reservation: physical address, access width and value loaded by LR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation {
    pub pa: u64,
    pub size: u8,
    pub value: u64,
}

/// Architectural state of one RISC-V hart.
pub struct ArchState {
    pub cpu_type: RiscvCpuType,
    pub regs: [u64; 32],
    pub fregs: [u64; 32],
    pub vregs: [[u64; 2]; 32],
    pub pc: u64,
    pub halted: bool,
    pub csr: CsrFile,
    pub reservation: Option<Reservation>,
    pub priv_mode: u8,
    pub insn_size: u64,
    pub insn_count: u64,
    pub idle_time: u64,
    pub wfi: bool,
    pub wfi_pulse: bool,
    pub cur_raw: u32,
    pub suppress_instret: bool,
    /// An interrupt-enabling CSR write requests an interrupt poll before the
    /// next instruction retires.
    pub(crate) irq_check_pending: bool,
    pub(crate) tlb: Tlb,
    pub(crate) read_fast_tlb: FastTlb,
    pub(crate) write_fast_tlb: FastTlb,
    /// Interpreter-only direct fetch translation cache, cleared by
    /// `flush_fast_tlb` (privilege/CSR/SFENCE/mapping-epoch/lease changes).
    fetch_cache: [FetchCacheEntry; FETCH_CACHE_SIZE],
    fetch_cache_generation: u64,
}

impl ArchState {
    pub fn new(cpu_type: RiscvCpuType, pc: u64) -> Self {
        Self {
            cpu_type,
            regs: [0; 32],
            fregs: [0; 32],
            vregs: [[0; 2]; 32],
            pc,
            halted: false,
            csr: CsrFile::new_with_type(0, cpu_type),
            reservation: None,
            priv_mode: csr::PRV_M,
            insn_size: 4,
            insn_count: 0,
            idle_time: 0,
            wfi: false,
            wfi_pulse: false,
            cur_raw: 0,
            suppress_instret: false,
            irq_check_pending: false,
            tlb: mmu::Tlb::new(),
            read_fast_tlb: FastTlb::new(),
            write_fast_tlb: FastTlb::new(),
            fetch_cache: [FetchCacheEntry::empty(); FETCH_CACHE_SIZE],
            fetch_cache_generation: 1,
        }
    }

    /// Reset architectural state for a hart restarting at `pc`.
    pub(crate) fn reset(&mut self, pc: u64) {
        self.regs = [0; 32];
        self.fregs = [0; 32];
        self.pc = pc;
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
        self.tlb.flush();
        self.flush_fast_tlb();
        self.suppress_instret = false;
        self.irq_check_pending = false;
    }

    pub fn cpu_type(&self) -> RiscvCpuType {
        self.cpu_type
    }

    pub fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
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
    /// Reserved modes are clamped to U-mode so malformed state cannot bypass
    /// page-table permission checks.
    pub(crate) fn enter_priv(&mut self, mode: u8) {
        let mode = if matches!(mode, csr::PRV_U | csr::PRV_S | csr::PRV_M) {
            mode
        } else {
            csr::PRV_U
        };
        if mode != self.priv_mode {
            self.priv_mode = mode;
            self.tlb.flush();
            self.flush_fast_tlb();
        }
    }

    pub(crate) fn flush_fast_tlb(&mut self) {
        // Entries use `UnsafeCell` because generated JIT code can read and
        // write the tables through raw pointers between helper calls. Clear
        // through raw writes without forming Rust references to the entries.
        for e in self.read_fast_tlb.iter() {
            // SAFETY: this thread holds `&mut self` and no JIT block is
            // executing; the write targets the interior-mutable entry.
            unsafe { std::ptr::write(e.get(), FastTlbEntry::invalid()) };
        }
        for e in self.write_fast_tlb.iter() {
            // SAFETY: same as above.
            unsafe { std::ptr::write(e.get(), FastTlbEntry::invalid()) };
        }
        let next = self.fetch_cache_generation.wrapping_add(1);
        if next == 0 {
            self.fetch_cache = [FetchCacheEntry::empty(); FETCH_CACHE_SIZE];
            self.fetch_cache_generation = 1;
        } else {
            self.fetch_cache_generation = next;
        }
    }

    /// Host address for a validated interpreter fetch translation, or `None`.
    pub(crate) fn fetch_cache_lookup(&self, va: u64) -> Option<u64> {
        let va_page = va >> 12;
        let entry = &self.fetch_cache[(va_page as usize) & (FETCH_CACHE_SIZE - 1)];
        if entry.tag == va_page && entry.generation == self.fetch_cache_generation {
            Some(entry.addend.wrapping_add(va))
        } else {
            None
        }
    }

    /// Record a validated direct host translation for an instruction page.
    pub(crate) fn fetch_cache_fill(&mut self, va: u64, addend: u64) {
        let va_page = va >> 12;
        let generation = self.fetch_cache_generation;
        self.fetch_cache[(va_page as usize) & (FETCH_CACHE_SIZE - 1)] = FetchCacheEntry {
            tag: va_page,
            addend,
            generation,
        };
    }

    /// Flush translation caches when a privilege transition changed the
    /// effective data-access privilege without changing `priv_mode` (for
    /// example MPRV/MPP changes across a trap or MRET).
    pub(crate) fn flush_translation_if_priv_changed(&mut self, before: u8) {
        if self.effective_priv(mmu::AccessType::Load) != before {
            self.tlb.flush();
            self.flush_fast_tlb();
        }
    }

    /// Privilege level used for a data access. `mstatus.MPRV` makes M-mode
    /// perform loads and stores as the mode recorded in `MPP`.
    pub(crate) fn effective_priv(&self, access: mmu::AccessType) -> u8 {
        if !matches!(access, mmu::AccessType::Fetch)
            && self.priv_mode == csr::PRV_M
            && self.csr.mstatus & csr::MSTATUS_MPRV != 0
        {
            match ((self.csr.mstatus & csr::MSTATUS_MPP_MASK) >> 11) as u8 {
                csr::PRV_S | csr::PRV_M => ((self.csr.mstatus & csr::MSTATUS_MPP_MASK) >> 11) as u8,
                _ => csr::PRV_U,
            }
        } else {
            self.priv_mode
        }
    }

    pub(crate) fn set_rd(&mut self, rd: u8, val: u64) {
        if rd != 0 {
            self.regs[rd as usize] = val;
        }
    }

    /// Illegal-instruction trap carrying the faulting instruction bits in
    /// `stval`/`mtval` (required by the RT-Smart lazy vector-enable handler).
    pub(crate) fn illegal_insn(&mut self) -> StepOutcome {
        let raw = self.cur_raw;
        // A vector trap while VS is Off is the kernel's lazy-enable signal,
        // not a coverage gap; the retry (with VS on) is the one that counts.
        if matches!(raw & 0x7f, 0x07 | 0x27 | 0x57) && self.csr.mstatus & csr::MSTATUS_VS_MASK != 0
        {
            rvv_census::record_trap(raw, self.pc);
        }
        self.take_trap(2, raw as u64)
    }

    pub(crate) fn take_trap(&mut self, cause: u64, tval: u64) -> StepOutcome {
        // Any trap wakes a hart parked in WFI and invalidates LR/SC state.
        self.wfi = false;
        self.reservation = None;
        let before_priv = self.effective_priv(mmu::AccessType::Load);
        let delegated = self.priv_mode <= csr::PRV_S && self.csr.is_delegated(cause);

        let is_interrupt = cause & (1u64 << 63) != 0;
        let kind = if is_interrupt {
            "interrupt"
        } else {
            "exception"
        };
        let to = if delegated { "S" } else { "M" };
        tracing::trace!(
            target: "rhetsim::trace::int",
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
                StepOutcome::Halt
            } else {
                self.pc = target;
                self.enter_priv(csr::PRV_S);
                self.flush_translation_if_priv_changed(before_priv);
                StepOutcome::Trap { cause, tval }
            }
        } else {
            let target = self.csr.trap_enter_m(self.pc, cause, tval, self.priv_mode);
            if target == 0 {
                self.halted = true;
                StepOutcome::Halt
            } else {
                self.pc = target;
                self.enter_priv(csr::PRV_M);
                self.flush_translation_if_priv_changed(before_priv);
                StepOutcome::Trap { cause, tval }
            }
        }
    }

    pub(crate) fn trace_trap_return(&self, kind: &str, target: u64, mode: u8) {
        tracing::trace!(
            target: "rhetsim::trace::int",
            hart = self.csr.mhartid,
            kind = %kind,
            target = format_args!("0x{:X}", target),
            from = %priv_name(self.priv_mode),
            to = %priv_name(mode),
            "trap return"
        );
    }
}
