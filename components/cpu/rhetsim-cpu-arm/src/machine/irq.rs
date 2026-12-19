//! Generic interrupt and timer service wiring for the AArch64 CPU.

use crate::isa::sysreg::{
    SYSREG_ICC_BPR1, SYSREG_ICC_EOIR1, SYSREG_ICC_IAR1, SYSREG_ICC_IGRPEN1, SYSREG_ICC_PMR,
};
use crate::machine::state::ArmCpu;
use rhetsim_kit::rhetsim_core::irq::{IrqController, IrqLineId, IrqProvider, TimerSource};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::RealizeCtx;
use std::sync::Arc;

const LINE_IRQ: &str = "irq";

impl ArmCpu {
    /// Wire this hart's IRQ input and CPU-interface controller from generic
    /// interrupt services. Called by `realize`; direct-construction tests use
    /// it as well instead of reaching for a concrete controller type.
    pub fn wire_irq_services(
        &mut self,
        hart: u32,
        provider: &dyn IrqProvider,
        controller: Arc<dyn IrqController>,
    ) {
        self.hart_id = hart;
        self.irq_line = provider.line(hart, &IrqLineId(LINE_IRQ.to_string()));
        self.irq_controller = Some(controller);
    }

    pub(crate) fn wire_hart_services(&mut self, ctx: &RealizeCtx<'_>, hart: u32) {
        let own = ctx.registry.get(&self.id);
        let mut providers: Vec<Arc<dyn IrqProvider>> = Vec::new();
        let mut controllers: Vec<Arc<dyn IrqController>> = Vec::new();
        let mut timers: Vec<Arc<dyn TimerSource>> = Vec::new();
        for unit in ctx.registry.all_units() {
            // Our own unit lock is held by the realize pass; never lock it.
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
            if let Some(controller) = guard.as_irq_controller() {
                controllers.push(controller);
            }
            if let Some(timer) = guard.as_timer_source() {
                timers.push(timer);
            }
        }
        providers.extend(ctx.shared_providers.iter().cloned());
        timers.extend(ctx.shared_timers.iter().cloned());

        self.hart_id = hart;
        let irq_id = IrqLineId(LINE_IRQ.to_string());
        self.irq_line = providers
            .iter()
            .find_map(|provider| provider.line(hart, &irq_id));
        self.irq_controller = controllers.into_iter().next();
        self.time_source = timers.into_iter().next();
    }

    pub(crate) fn check_interrupt(&mut self) -> bool {
        if self.daif & (1 << 7) != 0 {
            return false;
        }
        let pending = match &self.irq_line {
            Some(line) => line.is_asserted(),
            None => self
                .irq_controller
                .as_ref()
                .is_some_and(|controller| controller.pending_irq(self.hart_id).is_some()),
        };
        if !pending {
            return false;
        }
        self.elr_el1 = self.pc;
        self.spsr_el1 = (self.nzcv as u64) | (self.daif as u64);
        self.daif |= 1 << 7;
        self.pc = self.vbar_el1 + 0x480;
        true
    }

    pub(crate) fn read_icc_reg(&self, sysreg: u16) -> u64 {
        let Some(controller) = self.irq_controller.as_ref() else {
            return 0;
        };
        match sysreg {
            SYSREG_ICC_IAR1 => controller
                .acknowledge(self.hart_id)
                .map(u64::from)
                .unwrap_or(1023),
            SYSREG_ICC_PMR => u64::from(controller.priority_mask(self.hart_id)),
            SYSREG_ICC_BPR1 => u64::from(controller.binary_point(self.hart_id)),
            SYSREG_ICC_IGRPEN1 => u64::from(controller.group_enabled(self.hart_id)),
            _ => 0,
        }
    }

    pub(crate) fn write_icc_reg(&mut self, sysreg: u16, val: u64) {
        let Some(controller) = self.irq_controller.as_ref() else {
            return;
        };
        match sysreg {
            SYSREG_ICC_PMR => controller.set_priority_mask(self.hart_id, val as u8),
            SYSREG_ICC_EOIR1 => controller.end_of_interrupt(self.hart_id, val as u32),
            SYSREG_ICC_BPR1 => controller.set_binary_point(self.hart_id, val as u8),
            SYSREG_ICC_IGRPEN1 => controller.set_group_enabled(self.hart_id, val & 1 != 0),
            _ => {}
        }
    }
}
