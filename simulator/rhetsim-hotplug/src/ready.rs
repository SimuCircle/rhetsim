//! Generation-latched domain ready gate.

use rhetsim_core::error::OrchestrationError;
use serde::{Deserialize, Serialize};

/// One ready-gate poll result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyPoll {
    /// The ready condition is not met yet.
    Pending,
    /// The ready condition matched (and is latched for this generation).
    Ready,
    /// The step budget elapsed before the ready condition matched.
    Timeout,
}

/// Ready-gate state with level probing and a per-generation latch.
///
/// A gate is armed once per plug/reboot generation. The first matching
/// register value latches; later polls in the same generation return
/// [`ReadyPoll::Ready`] without re-evaluating. Re-arming opens a new
/// generation and clears the latch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyGate {
    register: u8,
    expected: u64,
    timeout_steps: u64,
    generation: u64,
    latched: bool,
    retired: u64,
}

impl ReadyGate {
    /// Create an unarmed gate for `register` expecting `expected`.
    pub fn new(register: u8, expected: u64, timeout_steps: u64) -> Self {
        Self {
            register,
            expected,
            timeout_steps: timeout_steps.max(1),
            generation: 0,
            latched: false,
            retired: 0,
        }
    }

    /// Open a new generation and clear the latch/timeout counter.
    pub fn arm(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.latched = false;
        self.retired = 0;
    }

    /// DATA register index polled by this gate.
    pub fn register(&self) -> u8 {
        self.register
    }

    /// Expected register value.
    pub fn expected(&self) -> u64 {
        self.expected
    }

    /// Current generation number (incremented on every arm).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the current generation has latched ready.
    pub fn is_latched(&self) -> bool {
        self.latched
    }

    /// Poll the ready register level once.
    pub fn poll(
        &mut self,
        probe: impl FnOnce(u8) -> Result<u64, OrchestrationError>,
    ) -> Result<ReadyPoll, OrchestrationError> {
        if self.latched {
            return Ok(ReadyPoll::Ready);
        }
        let value = probe(self.register)?;
        if value == self.expected {
            self.latched = true;
            return Ok(ReadyPoll::Ready);
        }
        self.retired = self.retired.saturating_add(1);
        if self.retired >= self.timeout_steps {
            Ok(ReadyPoll::Timeout)
        } else {
            Ok(ReadyPoll::Pending)
        }
    }
}
