//! Narrow memory and machine-environment contract used by ISA execution.

use crate::isa::arch::ArchState;
use crate::isa::mmu::{AccessType, PageFault};
use rhetsim_kit::error::RhetResult;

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

    /// Fallible physical read; bus errors must propagate to guest faults.
    fn phys_read_checked(&mut self, state: &ArchState, addr: u64, size: usize) -> RhetResult<u64> {
        Ok(self.phys_read(state, addr, size))
    }

    /// Fetch read for a translated instruction at `va`/`pa`; backends may
    /// serve it through a direct-memory page cache after the caller has
    /// completed MMU/PMP translation.
    fn fetch_read(
        &mut self,
        state: &mut ArchState,
        _va: u64,
        pa: u64,
        size: usize,
    ) -> RhetResult<u64> {
        self.phys_read_checked(state, pa, size)
    }

    /// Fallible physical write; bus errors must propagate to guest faults.
    fn phys_write_checked(
        &mut self,
        state: &ArchState,
        addr: u64,
        size: usize,
        value: u64,
    ) -> RhetResult<()> {
        self.phys_write(state, addr, size, value);
        Ok(())
    }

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

    /// Fallible variant of [`MemoryOps::amo`] used by instruction execution.
    fn amo_checked(
        &mut self,
        state: &mut ArchState,
        funct5: u8,
        funct3: u8,
        rd: u8,
        src: u64,
        pa: u64,
    ) -> RhetResult<()> {
        self.amo(state, funct5, funct3, rd, src, pa);
        Ok(())
    }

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

    /// Invalidate translated blocks whose guest PC lies in `[start, end)`.
    fn invalidate_code_range(&mut self, _start: u64, _end: u64) {
        self.invalidate_code();
    }

    /// Leaf-granule mask for an SFENCE.VMA specific address (`None` = unknown,
    /// caller falls back to a full invalidation).
    fn sfence_page_mask(&mut self, _state: &ArchState, _va: u64) -> Option<u64> {
        None
    }

    /// Record a write to `satp` for diagnostics.
    fn note_satp_write(&mut self) {}

    /// Notify the backend that `misa` changed so cached translations and
    /// profile/extension gates can be updated.
    fn note_misa_write(&mut self, _state: &mut ArchState, _misa: u64) {}

    /// Poll interrupt lines and deliver a pending interrupt, if any.
    fn check_interrupt(&mut self, _state: &mut ArchState) {}
}
