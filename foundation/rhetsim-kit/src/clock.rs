//! Clock handle for component authors.
//!
//! A deterministic manual clock: it never reads the host wall clock and is
//! advanced explicitly by the platform or a conformance test. Components use
//! it for elapsed-time accounting; the realizer injects the scheduler-owned
//! shared clock into every component build context.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::time::ClockDomain;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Deterministic virtual clock.
#[derive(Clone, Default)]
pub struct Clock {
    now_ns: Arc<AtomicU64>,
}

impl Clock {
    /// Create a clock at time zero.
    pub fn manual() -> Self {
        Self::default()
    }

    /// Current time in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        self.now_ns.load(Ordering::SeqCst)
    }

    /// Advance by `delta_ns`, returning the new time.
    pub fn advance_by(&self, delta_ns: u64) -> u64 {
        self.now_ns.fetch_add(delta_ns, Ordering::SeqCst) + delta_ns
    }

    /// Set the current time (used when attaching or resuming a scheduler).
    pub fn set_now_ns(&self, now_ns: u64) {
        self.now_ns.store(now_ns, Ordering::SeqCst);
    }

    /// Advance to an absolute time; moving backwards is an error.
    pub fn advance_to(&self, now_ns: u64) -> RhetResult<u64> {
        let mut current = self.now_ns.load(Ordering::SeqCst);
        loop {
            if now_ns < current {
                return Err(RhetError::InvalidState(format!(
                    "clock cannot move backwards: {current} -> {now_ns}"
                )));
            }
            match self
                .now_ns
                .compare_exchange(current, now_ns, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Ok(now_ns),
                Err(observed) => current = observed,
            }
        }
    }
}

/// Per-domain clock reference inside a bound execution scope.
///
/// v1 keeps one scheduler virtual timeline per scope, while a domain may
/// declare its own clock ratio/frequency relative to that scope clock. The
/// reference is metadata plus a deterministic conversion helper; clock
/// gating and dynamic frequency scaling remain out of scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomainClock {
    scope_clock: ClockDomain,
    ratio_num: u32,
    ratio_den: u32,
    frequency_hz: Option<u64>,
}

impl DomainClock {
    /// Create a domain clock derived from `scope_clock`.
    ///
    /// A zero numerator/denominator is normalized to 1 so callers that do
    /// not validate first cannot divide by zero.
    pub fn new(
        scope_clock: ClockDomain,
        ratio_num: u32,
        ratio_den: u32,
        frequency_hz: Option<u64>,
    ) -> Self {
        Self {
            scope_clock,
            ratio_num: ratio_num.max(1),
            ratio_den: ratio_den.max(1),
            frequency_hz,
        }
    }

    /// Clock domain of the bound execution scope.
    pub fn scope_clock(&self) -> ClockDomain {
        self.scope_clock
    }

    /// Ratio `(num, den)` of domain time units per scope time unit.
    pub fn ratio(&self) -> (u32, u32) {
        (self.ratio_num, self.ratio_den)
    }

    /// Optional declared nominal frequency in Hz.
    pub fn frequency_hz(&self) -> Option<u64> {
        self.frequency_hz
    }

    /// Convert a scope timestamp in nanoseconds to this domain's local time.
    pub fn local_ns(&self, scope_ns: u64) -> u64 {
        let scaled = u128::from(scope_ns) * u128::from(self.ratio_num) / u128::from(self.ratio_den);
        u64::try_from(scaled).unwrap_or(u64::MAX)
    }
}
