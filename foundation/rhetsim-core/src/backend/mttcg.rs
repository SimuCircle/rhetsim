//! MTTCG execution contracts.
//!
//! The engine lives in the simulator runtime; these traits are part of the
//! foundation so per-arch CPU adapters do not depend on the simulator.

use crate::wake::WakeHook;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

/// One guest hart driven by the MTTCG engine.
pub trait MttcgHart: Send {
    fn exec(&mut self, slice: u64) -> Result<u64, String>;
    fn is_halted(&self) -> bool;
    fn is_waiting_for_interrupt(&self) -> bool;
    fn sync_interrupts(&mut self);
    fn wake_from_wfi(&mut self) -> bool;
    fn resume_from_wfi(&mut self);
    fn insn_count(&self) -> u64;
    fn pc(&self) -> u64;
    /// Earliest enabled timer deadline, or `u64::MAX` when no timer is armed
    /// within `horizon` ticks from now.
    fn wake_deadline(&self, horizon: u64) -> u64;
    /// Wire this hart into the shared clock and the host fence epoch.
    fn enable_mttcg(&mut self, clock: Arc<AtomicU64>, fence_epoch: Arc<AtomicU64>);
}

/// Shared timer, interrupt controller and console hooks used by the engine.
pub trait MttcgPlatform: Send + Sync {
    fn num_harts(&self) -> usize;
    fn shared_clock(&self) -> Arc<AtomicU64>;
    fn mtime(&self) -> u64;
    fn tick(&self, steps: u64);
    /// Install (or clear) the wake hook on every device that can wake a hart.
    fn set_wake_hook(&self, hook: Option<WakeHook>);
    /// Enable/disable shared interrupt claims while harts run concurrently.
    fn set_smp_claim(&self, enabled: bool);
    fn take_uart_output(&self) -> Vec<u8>;
}
