//! Free-running MTTCG adapter for the RISC-V CPU component.

use crate::cpu::smp::AtomicMonitor;
use crate::cpu::state::RiscvCpu;
use crate::isa::csr;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_kit::boot::{BootContext, BootProtocol};
use rhetsim_kit::unit::Unit;
use std::any::Any;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

/// One `RiscvCpu` wrapped for the unified free-running scheduler.
pub struct RiscvMttcgHart {
    /// The guest hart state.
    pub cpu: RiscvCpu,
    hart: usize,
    platform: Arc<dyn MttcgPlatform>,
    monitor: Arc<AtomicMonitor>,
}

impl RiscvMttcgHart {
    /// Create a hart adapter for `cpu` at index `hart`.
    pub fn new(cpu: RiscvCpu, hart: usize, platform: Arc<dyn MttcgPlatform>) -> Self {
        Self {
            cpu,
            hart,
            platform,
            monitor: Arc::new(AtomicMonitor::new()),
        }
    }
}

impl MttcgHart for RiscvMttcgHart {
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
        self.cpu.sync_interrupts();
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
        let file = self.cpu.csr();
        let now = self.cpu.time();
        let mut deadline = u64::MAX;
        if file.mie & csr::MIP_MTIP != 0 {
            deadline = deadline.min(self.platform.hart_timer_deadline(self.hart, horizon));
        }
        if file.mie & csr::MIP_STIP != 0 {
            if file.sstc_active {
                deadline = deadline.min(file.stimecmp);
            } else {
                deadline = deadline.min(
                    self.platform
                        .hart_supervisor_timer_deadline(self.hart, horizon),
                );
            }
        }
        if deadline != u64::MAX && deadline > now.saturating_add(horizon) {
            deadline = u64::MAX;
        }
        deadline
    }

    fn has_external_wake_source(&self) -> bool {
        let file = self.cpu.csr();
        file.mie & (csr::MIP_MEIP | csr::MIP_SEIP | csr::MIP_MSIP | csr::MIP_SSIP) != 0
    }

    fn enable_mttcg(&mut self, clock: Arc<AtomicU64>, fence_epoch: Arc<AtomicU64>) {
        self.cpu
            .enable_mttcg(clock, fence_epoch, self.monitor.clone());
    }

    fn disable_direct_memory(&mut self) {
        self.cpu.disable_direct_memory();
    }

    fn atomic_monitor_handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        Some(Arc::clone(&self.monitor) as Arc<dyn std::any::Any + Send + Sync>)
    }

    fn set_atomic_monitor(&mut self, monitor: Option<Arc<dyn std::any::Any + Send + Sync>>) {
        if let Some(monitor) = monitor {
            if let Ok(shared) = monitor.downcast::<AtomicMonitor>() {
                self.monitor = shared;
            }
        }
    }

    fn reset_state(&mut self) -> Result<(), String> {
        Unit::reset(&mut self.cpu).map_err(|error| error.to_string())
    }

    fn reload_boot(&mut self, boot: &BootContext) -> Result<(), String> {
        self.cpu
            .prepare_boot(boot)
            .map_err(|error| error.to_string())?;
        self.cpu.csr_mut().mhartid = self.hart as u64;
        self.cpu.initiator = self.hart as u32;
        self.cpu.apply_boot_handoff(self.hart as u32);
        Ok(())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
