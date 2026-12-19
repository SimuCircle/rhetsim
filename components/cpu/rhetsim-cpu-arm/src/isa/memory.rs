//! Instruction-set view of memory, system-register side effects and hints.

use crate::isa::arch::{ArchState, ExclusiveAccess, StepOutcome};
use crate::isa::decode::{AtomicOp, BarrierKind};
use crate::isa::mmu::{AccessFault, AccessType, TlbInvalidation};

/// Machine environment contract consumed by ISA execution.
pub trait MemoryOps {
    /// Instruction fetch with translation and execute permission checks.
    fn instruction_fetch(&mut self, state: &mut ArchState, va: u64) -> Result<u32, AccessFault>;

    /// Guest load with translation and permission checks.
    fn load(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        access: AccessType,
    ) -> Result<u64, AccessFault>;

    /// Guest store with translation and permission checks.
    fn store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), AccessFault>;

    /// Exclusive load (LDXR/LDAXR family).
    fn exclusive_load(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        _acquire: bool,
    ) -> Result<u64, AccessFault> {
        let value = self.load(state, va, size, AccessType::Load)?;
        state.exclusive = Some(ExclusiveAccess {
            addr: va,
            size: size as u8,
            value: value & crate::isa::atomic::size_mask(size as u8),
        });
        Ok(value)
    }

    /// Exclusive store (STXR/STLXR family). Returns true when the store
    /// succeeded; the reservation is always consumed.
    fn exclusive_store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
        _release: bool,
    ) -> Result<bool, AccessFault> {
        let matches = state
            .exclusive
            .is_some_and(|reservation| reservation.addr == va && reservation.size == size as u8);
        state.exclusive = None;
        if matches {
            self.store(state, va, size, value)?;
        }
        Ok(matches)
    }

    /// Atomic read-modify-write (LSE LDADD/LDCLR/... family). Returns the old
    /// value and performs the operation atomically with respect to other harts.
    fn atomic_rmw(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        operand: u64,
        op: AtomicOp,
    ) -> Result<u64, AccessFault> {
        let old = self.load(state, va, size, AccessType::Load)?;
        let mask = crate::isa::atomic::size_mask(size as u8);
        let new = crate::isa::atomic::apply_atomic(op, old, operand, size as u8);
        self.store(state, va, size, new & mask)?;
        Ok(old & mask)
    }

    /// Compare-and-swap (CAS family). Returns the old value; stores `new` when
    /// the old value matches `expected`.
    fn compare_and_swap(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        expected: u64,
        new: u64,
    ) -> Result<u64, AccessFault> {
        let old = self.load(state, va, size, AccessType::Load)?;
        let mask = crate::isa::atomic::size_mask(size as u8);
        let old_masked = old & mask;
        if old_masked == expected & mask {
            self.store(state, va, size, new & mask)?;
        }
        Ok(old_masked)
    }

    /// Instruction-cache maintenance (IC IVAU / IC IALLU).
    fn invalidate_icache(&mut self, _state: &mut ArchState, _va: Option<u64>) {}

    /// Read a machine-owned system register (ICC_* forwarding).
    fn read_sysreg(&mut self, _state: &ArchState, _encoding: u16) -> Option<u64> {
        None
    }

    /// Write a machine-owned system register; returns true when recognised.
    fn write_sysreg(&mut self, _state: &mut ArchState, _encoding: u16, _value: u64) -> bool {
        false
    }

    /// Counter value used by the Generic Timer.
    fn timer_ticks(&self, state: &ArchState) -> u64 {
        state.insn_count
    }

    /// Barrier semantics hook.
    fn barrier(&mut self, _state: &mut ArchState, _kind: BarrierKind) {}

    /// WFI/WFE hint hook.
    fn wfi(&mut self, _state: &mut ArchState) -> StepOutcome {
        StepOutcome::Wfi
    }

    /// TLBI operation hook.
    fn invalidate_tlb(&mut self, _state: &mut ArchState, _op: TlbInvalidation) {}
}
