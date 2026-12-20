//! Narrow memory and machine-environment contract used by ISA execution.

use crate::isa::arch::ArchState;
use crate::isa::mmu::{AccessType, PageFault};

/// Physical and virtual memory operations plus the machine-level side-effect
/// hooks required by architectural instructions.
pub trait MemoryOps {
    /// Translate a virtual address, validate PMP and return the physical
    /// address (caches live in the implementation or in `ArchState`).
    fn translate(
        &mut self,
        state: &mut ArchState,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<u64, PageFault>;

    /// Unchecked physical read used for page-table walks and device accesses.
    fn phys_read(&mut self, state: &ArchState, addr: u64, size: usize) -> u64;

    /// Unchecked physical write used for device accesses.
    fn phys_write(&mut self, state: &ArchState, addr: u64, size: usize, value: u64);

    /// Guest load with translation and PMP checks.
    fn load(&mut self, state: &mut ArchState, va: u64, size: usize) -> Result<u64, PageFault>;

    /// Guest store with translation and PMP checks.
    fn store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), PageFault>;

    /// Execute an LR/SC/AMO operation against `pa`, updating `state`.
    fn amo(&mut self, state: &mut ArchState, funct5: u8, funct3: u8, rd: u8, src: u64, pa: u64);

    /// Virtual time observed by the `time` CSR.
    fn time(&self, state: &ArchState) -> u64 {
        state.insn_count.saturating_add(state.idle_time)
    }

    /// Architectural FENCE.I side effect (local/remote instruction-cache
    /// invalidation).
    fn fence_i(&mut self) {}

    /// Guest FENCE memory barrier.
    fn fence(&mut self) {}

    /// Invalidate translated code after a PMP/CSR policy change.
    fn invalidate_code(&mut self) {}

    /// Record a write to `satp` for diagnostics.
    fn note_satp_write(&mut self) {}

    /// Poll interrupt lines and deliver a pending interrupt, if any.
    fn check_interrupt(&mut self, _state: &mut ArchState) {}
}
