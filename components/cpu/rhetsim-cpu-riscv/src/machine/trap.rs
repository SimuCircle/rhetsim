//! Trap entry and interrupt delivery for the RISC-V hart.

use crate::csr;
use crate::machine::state::{priv_name, RiscvCpu};
use rhetsim_kit::diag::trace as trace_cat;

impl RiscvCpu {
    // ── Trap handling ─────────────────────────────────────────

    pub(crate) fn take_trap(&mut self, cause: u64, tval: u64) {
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

    pub(crate) fn check_interrupt(&mut self) -> bool {
        self.sync_irq_lines();
        if let Some(cause) = self.csr.pending_interrupt(self.priv_mode) {
            self.take_trap(csr::MCAUSE_INTERRUPT | cause, 0);
            true
        } else {
            false
        }
    }

    pub(crate) fn trace_trap_return(&self, kind: &str, target: u64, mode: u8) {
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
}
