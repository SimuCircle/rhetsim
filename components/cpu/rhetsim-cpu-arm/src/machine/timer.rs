//! Generic Timer state and PPI interrupt synchronization.

use crate::machine::state::ArmCpu;

const CNTP_CTL_ENABLE: u64 = 1 << 0;
const CNTP_CTL_IMASK: u64 = 1 << 1;
pub(crate) const PPI_EL1_PHYSICAL_TIMER: u32 = 30;
pub(crate) const PPI_EL1_VIRTUAL_TIMER: u32 = 27;

fn timer_asserted(ctl: u64, cval: u64, counter: u64) -> bool {
    ctl & CNTP_CTL_ENABLE != 0 && ctl & CNTP_CTL_IMASK == 0 && counter >= cval
}

impl ArmCpu {
    /// Read the current counter, preferring the wired platform timer.
    pub(crate) fn current_timer_counter(&self) -> u64 {
        self.time_source
            .as_ref()
            .map(|timer| timer.time_ticks())
            .unwrap_or(self.arch.insn_count)
    }

    /// Earliest armed Generic Timer deadline within `horizon`, if any.
    pub(crate) fn next_timer_deadline(&self, horizon: u64) -> u64 {
        let now = self.current_timer_counter();
        let end = now.saturating_add(horizon);
        let mut deadline = u64::MAX;
        for (ctl, cval) in [
            (
                self.arch.sysregs.cntp_ctl_el0,
                self.arch.sysregs.cntp_cval_el0,
            ),
            (
                self.arch.sysregs.cntv_ctl_el0,
                self.arch.sysregs.cntv_cval_el0,
            ),
        ] {
            if ctl & CNTP_CTL_ENABLE != 0 && ctl & CNTP_CTL_IMASK == 0 && cval > now && cval <= end
            {
                deadline = deadline.min(cval);
            }
        }
        deadline
    }

    /// Sync the physical/virtual timer comparator conditions to the GIC PPI
    /// lines through the generic interrupt-controller contract.
    pub(crate) fn sync_timer_irqs(&mut self) {
        let Some(controller) = self.irq_controller.clone() else {
            return;
        };
        let counter = self.current_timer_counter();
        let phys = timer_asserted(
            self.arch.sysregs.cntp_ctl_el0,
            self.arch.sysregs.cntp_cval_el0,
            counter,
        );
        let virt = timer_asserted(
            self.arch.sysregs.cntv_ctl_el0,
            self.arch.sysregs.cntv_cval_el0,
            counter,
        );
        // Timer PPIs are level-sensitive: while asserted, keep driving the
        // controller so a pending bit cleared by acknowledge/EOI reasserts.
        if phys || self.timer_ppi_asserted[0] {
            controller.set_private_irq(self.hart_id, PPI_EL1_PHYSICAL_TIMER, phys);
        }
        if virt || self.timer_ppi_asserted[1] {
            controller.set_private_irq(self.hart_id, PPI_EL1_VIRTUAL_TIMER, virt);
        }
        self.timer_ppi_asserted[0] = phys;
        self.timer_ppi_asserted[1] = virt;
    }
}
