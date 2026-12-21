//! Free-running MTTCG adapter for the AArch64 CPU component.

use crate::cpu::state::ArmCpu;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_kit::boot::{BootContext, BootProtocol};
use rhetsim_kit::unit::Unit;
use std::any::Any;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

/// One `ArmCpu` wrapped for the unified free-running scheduler.
pub struct ArmMttcgHart {
    /// The guest hart state.
    pub cpu: ArmCpu,
    hart: usize,
    platform: Arc<dyn MttcgPlatform>,
}

impl ArmMttcgHart {
    /// Create a hart adapter for `cpu` at index `hart`.
    pub fn new(cpu: ArmCpu, hart: usize, platform: Arc<dyn MttcgPlatform>) -> Self {
        Self {
            cpu,
            hart,
            platform,
        }
    }
}

impl MttcgHart for ArmMttcgHart {
    fn exec(&mut self, slice: u64) -> Result<u64, String> {
        self.cpu.exec(slice).map_err(|error| error.to_string())
    }

    fn is_halted(&self) -> bool {
        self.cpu.is_halted()
    }

    fn is_waiting_for_interrupt(&self) -> bool {
        self.cpu.is_waiting_for_interrupt()
    }

    fn sync_interrupts(&mut self) {
        self.cpu.sync_timer_irqs();
    }

    fn wake_from_wfi(&mut self) -> bool {
        self.cpu.wake_from_wfi()
    }

    fn resume_from_wfi(&mut self) {
        self.cpu.resume_from_wfi();
    }

    fn insn_count(&self) -> u64 {
        self.cpu.insn_count()
    }

    fn pc(&self) -> u64 {
        self.cpu.pc()
    }

    fn wake_deadline(&self, horizon: u64) -> u64 {
        let _ = &self.platform;
        self.cpu.next_timer_deadline(horizon)
    }

    fn has_external_wake_source(&self) -> bool {
        self.cpu.has_external_wake_source()
    }

    fn enable_mttcg(&mut self, _clock: Arc<AtomicU64>, _fence_epoch: Arc<AtomicU64>) {}

    fn reset_state(&mut self) -> Result<(), String> {
        Unit::reset(&mut self.cpu).map_err(|error| error.to_string())
    }

    fn reload_boot(&mut self, boot: &BootContext) -> Result<(), String> {
        self.cpu
            .prepare_boot(boot)
            .map_err(|error| error.to_string())?;
        self.cpu.hart_id = self.hart as u32;
        self.cpu.arch.sysregs.set_mpidr_hart(self.hart as u32);
        self.cpu.apply_boot_handoff();
        Ok(())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
