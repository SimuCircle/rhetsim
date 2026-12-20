//! Interrupt polling and delivery for the RISC-V hart.

use crate::isa::arch::ArchState;
use crate::isa::csr;
use crate::machine::irq::sync_irq_lines_state;
use crate::machine::state::RiscvCpu;
use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
use std::sync::Arc;

/// Poll interrupt lines and deliver a pending interrupt, if any.
pub(crate) fn check_interrupt_state(
    state: &mut ArchState,
    time: u64,
    irq_lines: &[Option<Arc<dyn IrqLineSource>>],
    stip_line_owned: &mut bool,
    ssip_line_owned: &mut bool,
    seip_line_owned: &mut bool,
) -> bool {
    sync_irq_lines_state(
        state,
        irq_lines,
        stip_line_owned,
        ssip_line_owned,
        seip_line_owned,
        time,
    );
    if let Some(cause) = state.csr.pending_interrupt(state.priv_mode) {
        state.take_trap(csr::MCAUSE_INTERRUPT | cause, 0);
        true
    } else {
        false
    }
}

impl RiscvCpu {
    pub(crate) fn check_interrupt(&mut self) -> bool {
        let time = self.time();
        check_interrupt_state(
            &mut self.arch,
            time,
            &self.irq_lines,
            &mut self.stip_line_owned,
            &mut self.ssip_line_owned,
            &mut self.seip_line_owned,
        )
    }
}
