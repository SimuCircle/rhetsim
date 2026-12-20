//! SimClock — the authoritative simulation clock.
//!
//! The scheduler owns one [`SimClock`] and shares its underlying
//! [`rhetsim_kit::Clock`] handle with the realizer (so component build
//! contexts read the same simulation time). MTTCG guest timer ticks remain a
//! guest-facing timer domain, while host-visible simulation time advances on
//! this single axis.

use rhetsim_kit::Clock;

/// Deterministic shared simulation clock in nanoseconds.
#[derive(Clone, Default)]
pub struct SimClock {
    inner: Clock,
}

impl SimClock {
    /// Create a clock at simulation time zero.
    pub fn new() -> Self {
        Self {
            inner: Clock::manual(),
        }
    }

    /// Wrap an existing shared component clock.
    pub fn from_clock(clock: Clock) -> Self {
        Self { inner: clock }
    }

    /// The underlying shared component clock handle.
    pub fn clock(&self) -> Clock {
        self.inner.clone()
    }

    /// Current simulation time in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        self.inner.now_ns()
    }

    /// Advance by `delta_ns`, returning the new time.
    pub fn advance(&self, delta_ns: u64) -> u64 {
        self.inner.advance_by(delta_ns)
    }

    /// Advance by `delta_ns`, returning the new time.
    pub fn advance_by(&self, delta_ns: u64) -> u64 {
        self.inner.advance_by(delta_ns)
    }

    /// Advance to an absolute time, refusing to move backwards.
    pub fn advance_to(&self, now_ns: u64) -> rhetsim_core::error::OmniResult<u64> {
        self.inner.advance_to(now_ns)
    }

    /// Set the current simulation time (used when resuming after a reboot).
    pub fn set_now_ns(&self, now_ns: u64) {
        self.inner.set_now_ns(now_ns);
    }
}
