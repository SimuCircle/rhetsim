//! Generic interrupt and timer service wiring for the AArch64 CPU.

use crate::cpu::state::ArmCpu;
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
        self.arch.sysregs.set_mpidr_hart(hart);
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
            if let Some(provider) =
                guard.capability_owned::<rhetsim_kit::unit::IrqProviderCapability>()
            {
                providers.push(provider);
            }
            if let Some(controller) =
                guard.capability_owned::<rhetsim_kit::unit::IrqControllerCapability>()
            {
                controllers.push(controller);
            }
            if let Some(timer) =
                guard.capability_owned::<rhetsim_kit::unit::TimerSourceCapability>()
            {
                timers.push(timer);
            }
        }
        providers.extend(ctx.shared_providers.iter().cloned());
        timers.extend(ctx.shared_timers.iter().cloned());

        self.hart_id = hart;
        self.arch.sysregs.set_mpidr_hart(hart);
        let irq_id = IrqLineId(LINE_IRQ.to_string());
        self.irq_line = providers
            .iter()
            .find_map(|provider| provider.line(hart, &irq_id));
        self.irq_controller = controllers.into_iter().next();
        self.time_source = timers.into_iter().next();
    }

    fn irq_pending(&self) -> bool {
        match &self.irq_line {
            Some(line) => line.is_asserted(),
            None => self
                .irq_controller
                .as_ref()
                .is_some_and(|controller| controller.pending_irq(self.hart_id).is_some()),
        }
    }

    pub(crate) fn check_interrupt(&mut self) -> bool {
        self.sync_timer_irqs();
        if self.arch.pstate.daif & (1 << 7) != 0 {
            return false;
        }
        if !self.irq_pending() {
            return false;
        }
        self.interrupts += 1;
        self.arch.take_irq();
        true
    }

    /// Whether the hart executed WFI and is parked waiting for an interrupt.
    pub fn is_waiting_for_interrupt(&self) -> bool {
        self.arch.wfi
    }

    /// Poll interrupt lines and wake from WFI when a wake-up event is pending.
    /// ARM WFI wakes on a pending interrupt even when PSTATE.I masks delivery;
    /// the interrupt is then taken at the next instruction boundary only if
    /// unmasked.
    pub fn wake_from_wfi(&mut self) -> bool {
        if !self.arch.wfi {
            return false;
        }
        self.sync_timer_irqs();
        if self.irq_pending() {
            self.arch.wfi = false;
            true
        } else {
            false
        }
    }

    /// Leave WFI without a pending interrupt (WFI is architecturally allowed
    /// to act as a NOP when there is no wake source).
    pub fn resume_from_wfi(&mut self) {
        self.arch.wfi = false;
    }
}
