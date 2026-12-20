//! WFI, virtual time and interrupt wake-up state for the RISC-V hart.

use crate::isa::arch::ArchState;
use crate::machine::state::{MttcgContext, RiscvCpu};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl RiscvCpu {
    /// Virtual time observed by the `time` CSR and the Sstc comparator.
    pub fn time(&self) -> u64 {
        time_value(&self.arch, &self.mttcg, &self.time_source)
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
}

/// Compute virtual time from architectural counters and the machine clock.
pub(crate) fn time_value(
    state: &ArchState,
    mttcg: &Option<MttcgContext>,
    time_source: &Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
) -> u64 {
    if let Some(ctx) = mttcg {
        return ctx.clock.load(Ordering::Acquire);
    }
    if let Some(source) = time_source {
        return source();
    }
    state.insn_count.saturating_add(state.idle_time)
}
