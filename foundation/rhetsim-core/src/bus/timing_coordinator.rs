//! Timing coordinator for drivers that own typed devices.
//!
//! The Scheduler drives `TimingModel`s through `SyncBus` when it owns the
//! units. The boot loop owns concrete device handles instead, so it registers
//! them here through [`SharedTimingModel`]; each device is wrapped in a
//! [`TimingBridge`] unit and bound to a private `SyncBus`. Time therefore
//! advances with the same semantics (deterministic order, due-event handling)
//! without a second timing implementation.

use crate::backend::timing::{TimingKind, TimingModel};
use crate::bus::sync_bus::SyncBus;
use crate::error::RhetResult;
use crate::sync::MutexExt;
use crate::unit::{Unit, UnitId};
use std::sync::{Arc, Mutex};

/// Shared, interior-mutable timing contract for a driver-owned device.
pub trait SharedTimingModel: Send + Sync {
    /// Absolute time of the next event, if any.
    fn next_event_ns(&self) -> Option<u64>;
    /// Validate that the device can advance to `now_ns` without side effects.
    fn validate_advance(&self, _now_ns: u64) -> RhetResult<()> {
        Ok(())
    }
    /// Advance the device to `now_ns`.
    fn advance_ns(&self, now_ns: u64) -> RhetResult<()>;
    /// Timing precision of the device.
    fn timing_kind(&self) -> TimingKind;
    /// Take the events raised since the last call.
    fn take_events(&self) -> u32;
}

/// `Unit`/`TimingModel` adapter that binds a [`SharedTimingModel`] to a bus.
pub struct TimingBridge {
    id: UnitId,
    kind: &'static str,
    model: Arc<dyn SharedTimingModel>,
}

impl TimingBridge {
    /// Wrap a shared timing model as a unit.
    pub fn new(id: UnitId, kind: &'static str, model: Arc<dyn SharedTimingModel>) -> Self {
        Self { id, kind, model }
    }
}

impl Unit for TimingBridge {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }
}

crate::unit::unit_capabilities! {
    TimingBridge {
        timing_model: |this| {
            Some(this)
        },
    }
}

impl TimingModel for TimingBridge {
    fn next_event_ns(&self) -> Option<u64> {
        self.model.next_event_ns()
    }

    fn validate_advance(&self, now_ns: u64) -> RhetResult<()> {
        self.model.validate_advance(now_ns)
    }

    fn advance(&mut self, now_ns: u64) -> RhetResult<()> {
        self.model.advance_ns(now_ns)
    }

    fn timing_kind(&self) -> TimingKind {
        self.model.timing_kind()
    }

    fn take_events(&mut self) -> u32 {
        self.model.take_events()
    }
}

/// Result of advancing the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimingAdvance {
    /// Coordinator time before the advance.
    pub from_ns: u64,
    /// Coordinator time after the advance.
    pub to_ns: u64,
    /// Completion/IRQ events raised during the advance.
    pub events: u32,
}

/// Framework timing driver for a boot loop that owns typed devices.
pub struct TimingCoordinator {
    bus: Mutex<SyncBus>,
}

impl TimingCoordinator {
    /// Create an empty coordinator.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            bus: Mutex::new(SyncBus::new(id, 1)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SyncBus> {
        self.bus.lock_or_recover()
    }

    /// Register a shared device model.
    pub fn add_model(
        &self,
        id: UnitId,
        kind: &'static str,
        model: Arc<dyn SharedTimingModel>,
    ) -> RhetResult<()> {
        let bridge: Box<dyn Unit> = Box::new(TimingBridge::new(id, kind, model));
        self.lock().add_unit(Arc::new(Mutex::new(bridge)));
        Ok(())
    }

    /// Current coordinator time in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        self.lock().current_time_ns()
    }

    /// Earliest pending event across all registered devices.
    pub fn next_event_ns(&self) -> Option<u64> {
        self.lock().next_event_ns()
    }

    /// Advance to an absolute nanosecond time and collect raised events.
    pub fn advance_to(&self, now_ns: u64) -> RhetResult<TimingAdvance> {
        let mut bus = self.lock();
        let from_ns = bus.current_time_ns();
        bus.advance_to(now_ns)?;
        let events = bus.take_events();
        Ok(TimingAdvance {
            from_ns,
            to_ns: now_ns,
            events,
        })
    }

    /// Advance to an absolute CLINT-tick time.
    pub fn advance_ticks(&self, ticks: u64, ns_per_tick: u64) -> RhetResult<TimingAdvance> {
        self.advance_to(ticks.saturating_mul(ns_per_tick))
    }
}
