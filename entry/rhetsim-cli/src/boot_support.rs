//! Shared boot-path constants and realized-unit timing adapter.

use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
use rhetsim_core::error::OmniResult;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::Unit;
use std::sync::{Arc, Mutex};

/// Batch idle jumps at most this much virtual time per iteration.
pub(crate) use rhetsim_control::FREE_RUNNING_IDLE_BATCH_JUMP as IDLE_BATCH_JUMP;
/// Timer deadlines further out than one hour are treated as "no timer".
pub(crate) use rhetsim_control::FREE_RUNNING_IDLE_HORIZON_TICKS as IDLE_HORIZON_TICKS;
/// CLINT timebase of the reference platforms (DTB `timebase-frequency`).
pub(crate) use rhetsim_control::FREE_RUNNING_TIMEBASE_HZ as TIMEBASE_HZ;

/// Convert CLINT mtime ticks to simulated nanoseconds.
pub(crate) fn clint_ticks_to_ns(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000_000_000 / TIMEBASE_HZ)
}
/// Marker printed by the initramfs /init.
pub(crate) const INIT_OK_MARKER: &[u8] = b"RHETSIM_INIT_OK";

/// First PLIC source used for the root ports' INTA#..INTD# lines. Each used
/// root port reserves four consecutive sources.
pub(crate) const PCI_INTX_IRQ_BASE: u32 = 32;
pub(crate) const PCI_INTX_LINES_PER_PORT: u32 = 4;

/// Shared timing adapter over a realized unit's `TimingModel` view.
pub(crate) struct UnitTimingModel {
    unit: Arc<Mutex<Box<dyn Unit>>>,
}

impl UnitTimingModel {
    pub(crate) fn new(unit: Arc<Mutex<Box<dyn Unit>>>) -> Self {
        Self { unit }
    }
}

impl SharedTimingModel for UnitTimingModel {
    fn next_event_ns(&self) -> Option<u64> {
        let mut guard = self.unit.lock_or_recover();
        guard
            .capability_mut::<rhetsim_kit::unit::TimingModelCapability>()?
            .next_event_ns()
    }

    fn advance_ns(&self, now_ns: u64) -> OmniResult<()> {
        let mut guard = self.unit.lock_or_recover();
        match guard.capability_mut::<rhetsim_kit::unit::TimingModelCapability>() {
            Some(model) => model.advance(now_ns),
            None => Ok(()),
        }
    }

    fn timing_kind(&self) -> TimingKind {
        let mut guard = self.unit.lock_or_recover();
        guard
            .capability_mut::<rhetsim_kit::unit::TimingModelCapability>()
            .map(|model| model.timing_kind())
            .unwrap_or(TimingKind::Loose)
    }

    fn take_events(&self) -> u32 {
        let mut guard = self.unit.lock_or_recover();
        guard
            .capability_mut::<rhetsim_kit::unit::TimingModelCapability>()
            .map(|model| model.take_events())
            .unwrap_or(0)
    }
}
