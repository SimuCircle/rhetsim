//! Checker — declarative memory-access validation.
//!
//! The checker is attached to a `MemBus` and validates each access against
//! the bus mapping (mapped range, alignment, access attributes). It can record
//! violations in warn mode or fail the access in fail mode.

use crate::error::{RhetError, RhetResult};
use crate::mem::{MemAccessKind, MemAccessSize};
use crate::sync::MutexExt;
use std::sync::Mutex;

/// Checker enforcement mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckerMode {
    /// No checks.
    #[default]
    Off,
    /// Record violations and let the access proceed.
    Warn,
    /// Record the violation and fail the access.
    Fail,
}

/// A single checker violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Stable rule name (`unmapped`, `misaligned`, `out_of_bounds`,
    /// `read_only`, `unreadable`).
    pub rule: &'static str,
    /// Accessed address.
    pub addr: u64,
    /// Access width.
    pub size: MemAccessSize,
    /// Access kind.
    pub kind: MemAccessKind,
    /// Initiator unit id.
    pub initiator: u32,
    /// Human-readable detail.
    pub detail: String,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {:?} {:?} at {:#x} (initiator {}): {}",
            self.rule, self.kind, self.size, self.addr, self.initiator, self.detail
        )
    }
}

/// Violation counts grouped by rule, in deterministic rule-name order.
///
/// Evidence gates use this to compare recorded violations against an expected
/// set without depending on event order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViolationSummary {
    /// Total recorded violations.
    pub total: usize,
    /// Counts per rule, sorted by rule name.
    pub by_rule: Vec<(String, usize)>,
}

impl ViolationSummary {
    /// Group `violations` by rule name.
    pub fn from_violations(violations: &[Violation]) -> Self {
        let mut counts = std::collections::BTreeMap::<&'static str, usize>::new();
        for violation in violations {
            *counts.entry(violation.rule).or_default() += 1;
        }
        Self {
            total: violations.len(),
            by_rule: counts
                .into_iter()
                .map(|(rule, count)| (rule.to_string(), count))
                .collect(),
        }
    }
}

/// Memory access checker.
pub trait Checker: Send + Sync {
    /// Enforcement mode.
    fn mode(&self) -> CheckerMode;

    /// Record a violation.
    fn record(&self, violation: Violation);

    /// All recorded violations.
    fn violations(&self) -> Vec<Violation>;

    /// Record a violation and fail the access in fail mode.
    fn report(&self, violation: Violation) -> RhetResult<()> {
        let message = violation.to_string();
        let mode = self.mode();
        self.record(violation);
        if mode == CheckerMode::Fail {
            Err(RhetError::CheckerViolation(message))
        } else {
            Ok(())
        }
    }
}

/// Maximum number of violations retained by the in-memory checker.
pub const MAX_VIOLATIONS: usize = 4096;

/// Default in-memory checker.
#[derive(Debug)]
pub struct MemChecker {
    mode: CheckerMode,
    violations: Mutex<Vec<Violation>>,
}

impl MemChecker {
    /// Create a checker with the given mode.
    pub fn new(mode: CheckerMode) -> Self {
        Self {
            mode,
            violations: Mutex::new(Vec::new()),
        }
    }
}

impl Default for MemChecker {
    fn default() -> Self {
        Self::new(CheckerMode::Off)
    }
}

impl Checker for MemChecker {
    fn mode(&self) -> CheckerMode {
        self.mode
    }

    fn record(&self, violation: Violation) {
        let mut violations = self.violations.lock_or_recover();
        if violations.len() < MAX_VIOLATIONS {
            violations.push(violation);
        }
    }

    fn violations(&self) -> Vec<Violation> {
        self.violations.lock_or_recover().clone()
    }
}
