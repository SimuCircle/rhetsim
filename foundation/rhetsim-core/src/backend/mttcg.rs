//! MTTCG execution contracts.
//!
//! The engine lives in the simulator runtime; these traits are part of the
//! foundation so per-arch CPU adapters do not depend on the simulator.

use crate::wake::WakeHook;
use std::any::Any;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// One guest hart driven by the MTTCG engine.
pub trait MttcgHart: Send + 'static {
    /// Execute up to `slice` instructions; returns the retired count.
    fn exec(&mut self, slice: u64) -> Result<u64, String>;
    /// Whether the hart has halted.
    fn is_halted(&self) -> bool;
    /// Whether the hart is parked in WFI.
    fn is_waiting_for_interrupt(&self) -> bool;
    /// Refresh the hart's pending-interrupt view.
    fn sync_interrupts(&mut self);
    /// Wake a WFI-parked hart; returns whether it was woken.
    fn wake_from_wfi(&mut self) -> bool;
    /// Leave the WFI state after a wake.
    fn resume_from_wfi(&mut self);
    /// Retired-instruction count.
    fn insn_count(&self) -> u64;
    /// Current guest PC.
    fn pc(&self) -> u64;
    /// Earliest enabled timer deadline, or `u64::MAX` when no timer is armed
    /// within `horizon` ticks from now.
    fn wake_deadline(&self, horizon: u64) -> u64;
    /// Whether an enabled asynchronous interrupt source (for example a PLIC
    /// external interrupt) can wake this hart without a finite timer
    /// deadline. When true, WFI must park until a device wake hint or the
    /// runtime safety poll instead of being treated as a no-op.
    fn has_external_wake_source(&self) -> bool {
        false
    }
    /// Wire this hart into the shared clock and the host fence epoch.
    fn enable_mttcg(&mut self, clock: Arc<AtomicU64>, fence_epoch: Arc<AtomicU64>);
    /// Drop any single-thread raw direct-memory fast-TLB handle before the
    /// engine runs this hart on a worker thread. Free-running harts always
    /// execute on worker threads, so raw guest-RAM pointers would race with
    /// supervisor-thread device polling; all guest accesses must use the
    /// synchronized MemBus instead.
    fn disable_direct_memory(&mut self) {}

    /// Platform-shared atomic monitor, when this hart provides one. The
    /// runtime takes the first hart's handle and distributes it to every
    /// hart through [`MttcgHart::set_atomic_monitor`] so AMO/LR/SC
    /// serialization is shared across the whole scope. Type-erased so the
    /// core contract stays component-agnostic.
    fn atomic_monitor_handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        None
    }

    /// Replace this hart's atomic monitor with the platform-shared one.
    fn set_atomic_monitor(&mut self, _monitor: Option<Arc<dyn std::any::Any + Send + Sync>>) {}

    /// Reset the hart to its power-on state (discard all guest state).
    fn reset_state(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// Reload boot assets and apply the architecture handoff after a cold
    /// power-on.
    fn reload_boot(&mut self, _boot: &crate::boot::BootContext) -> Result<(), String> {
        Ok(())
    }

    /// Recover the concrete hart after an engine run (Box<Self> receiver keeps
    /// the method object-safe).
    fn into_any(self: Box<Self>) -> Box<dyn Any>;
}

/// Shared timer, interrupt controller and console hooks used by the engine.
pub trait MttcgPlatform: Send + Sync + 'static {
    /// Number of guest harts.
    fn num_harts(&self) -> usize;
    /// Shared virtual clock.
    fn shared_clock(&self) -> Arc<AtomicU64>;
    /// Current timer value in ticks.
    fn mtime(&self) -> u64;
    /// Advance the shared timer by `steps`.
    fn tick(&self, steps: u64);
    /// Advance the shared timer for `Div` mode, dividing `steps` by the
    /// number of currently running harts. Platforms that can retain a
    /// fractional remainder across calls should override this so repeated
    /// short slices do not lose ticks to integer truncation.
    fn tick_div(&self, steps: u64, active_harts: u64) {
        self.tick(steps / active_harts.max(1));
    }
    /// Install (or clear) the wake hook on every device that can wake a hart.
    fn set_wake_hook(&self, hook: Option<WakeHook>);
    /// Enable/disable shared interrupt claims while harts run concurrently.
    fn set_smp_claim(&self, enabled: bool);
    /// Take buffered console output.
    fn take_uart_output(&self) -> Vec<u8>;

    /// Earliest machine timer deadline for `hart` within `horizon` ticks, or
    /// `u64::MAX` when none is armed.
    fn hart_timer_deadline(&self, _hart: usize, _horizon: u64) -> u64 {
        u64::MAX
    }

    /// Earliest supervisor timer deadline for `hart` within `horizon` ticks,
    /// or `u64::MAX` when none is armed.
    fn hart_supervisor_timer_deadline(&self, _hart: usize, _horizon: u64) -> u64 {
        u64::MAX
    }

    /// Whether the engine may advance the shared clock while all harts of
    /// this scope are parked. Shared-device groups disable per-scope idle
    /// advance so one parked scope cannot run the shared timer while another
    /// scope is still executing.
    fn idle_advance_allowed(&self) -> bool {
        true
    }

    /// Attempt to advance the shared clock/idle timer atomically.
    ///
    /// The engine calls this while holding its per-scope wake-hub lock after
    /// observing all live harts parked. Shared-device platforms override it
    /// to check group activity and perform the clock advance under the same
    /// critical section.
    fn try_advance_idle_clock(&self, advance: u64) -> bool {
        if !self.idle_advance_allowed() {
            return false;
        }
        self.shared_clock().fetch_add(advance, Ordering::Release);
        true
    }

    /// Mark a scope engine slice as active. Shared platform groups use this
    /// activity state to coordinate idle clock advancement across scopes.
    fn enter_scope_slice(&self) {}

    /// Publish whether every live hart in this slice is parked in WFI.
    fn set_all_harts_parked(&self, _all_parked: bool) {}

    /// Mark the scope engine slice as inactive (returned to the scheduler).
    fn leave_scope_slice(&self) {}

    /// Whether the engine may keep a single hart's direct-memory fast-TLB
    /// handle armed instead of dropping it before worker execution.
    ///
    /// Platforms return `true` only when this single-hart scope is the sole
    /// owner of the direct backing buffer and no host-poll hook, DMA engine
    /// or second free-running scope can touch that buffer concurrently. The
    /// default is `false`.
    fn direct_memory_allowed(&self) -> bool {
        false
    }
}
