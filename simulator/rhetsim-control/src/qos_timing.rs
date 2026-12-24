//! Boundary fabric QoS timing helpers shared by generic and boot paths.
//!
//! `TimedQosAdapter` is a `SharedTimingModel`; the platform owns one
//! `TimingCoordinator` per execution group so the coordinator (via `SyncBus`)
//! remains the single time owner. Completed transactions are drained as
//! observed `qos.completion` timeline events with their deterministic
//! `ready_ns` breakdown and declarative traffic class.

use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingAdvance, TimingCoordinator};
use rhetsim_core::error::RhetResult;
use rhetsim_core::irq::TimerSource;
use rhetsim_core::qos::{QosCompletion, TimedQosAdapter};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::{ClockDomain, TimelineHandle};
use rhetsim_core::unit::UnitId;
use rhetsim_kit::BoundarySync;
use std::sync::{Arc, Mutex};

/// Record one QoS completion as an observed timeline event.
pub fn record_qos_completion(
    timeline: &TimelineHandle,
    adapter: &TimedQosAdapter,
    completion: &QosCompletion,
) {
    let class = adapter.traffic_class().unwrap_or("-");
    timeline.lock_or_recover().record_observed(
        completion.ready_ns,
        ClockDomain::Sim,
        "qos.completion",
        format!(
            "id={} arrival={} start={} ready={} latency={} transfer={} queue_delay={} class={}",
            completion.id,
            completion.arrival_ns,
            completion.start_ns,
            completion.ready_ns,
            completion.latency_ns,
            completion.transfer_ns,
            completion.queue_delay_ns,
            class
        ),
    );
}

/// Drain completed transactions from every adapter into `timeline`.
pub fn drain_qos_completions(adapters: &[Arc<TimedQosAdapter>], timeline: Option<&TimelineHandle>) {
    for adapter in adapters {
        for completion in adapter.drain_completions() {
            if let Some(timeline) = timeline {
                record_qos_completion(timeline, adapter, &completion);
            }
        }
    }
}

/// One coordinator driving a set of fabric QoS adapters on a scope clock.
pub struct FabricQosClock {
    coordinator: Arc<TimingCoordinator>,
    adapters: Vec<Arc<TimedQosAdapter>>,
    timeline: Option<TimelineHandle>,
}

impl FabricQosClock {
    /// Build a clock over `adapters`; returns `None` when there is no adapter.
    pub fn new(
        adapters: Vec<Arc<TimedQosAdapter>>,
        timeline: Option<TimelineHandle>,
    ) -> Result<Option<Self>, String> {
        if adapters.is_empty() {
            return Ok(None);
        }
        let coordinator = Arc::new(TimingCoordinator::new("fabric-qos"));
        for (index, adapter) in adapters.iter().enumerate() {
            coordinator
                .add_model(
                    UnitId::new(format!("fabric-qos-{index}")),
                    "fabric-qos",
                    Arc::clone(adapter) as Arc<dyn SharedTimingModel>,
                )
                .map_err(|error| format!("register fabric QoS timing: {error}"))?;
        }
        Ok(Some(Self {
            coordinator,
            adapters,
            timeline,
        }))
    }

    /// Advance the QoS adapters to the scope's local nanosecond time.
    pub fn advance_to_ns(&self, now_ns: u64) -> Result<(), String> {
        self.coordinator
            .advance_to(now_ns)
            .map_err(|error| error.to_string())?;
        drain_qos_completions(&self.adapters, self.timeline.as_ref());
        Ok(())
    }

    /// Earliest pending QoS completion deadline in nanoseconds.
    pub fn next_event_ns(&self) -> Option<u64> {
        self.coordinator.next_event_ns()
    }
}

/// Serializes reading a shared timer and advancing one coordinator so
/// parallel free-running scopes sharing a device set cannot observe an older
/// timer snapshot after a newer one and move coordinator time backwards.
pub struct SerializedTimingPoller {
    coordinator: Arc<TimingCoordinator>,
    lock: Mutex<()>,
    boundary_sync: Option<Arc<BoundarySyncPoller>>,
}

impl SerializedTimingPoller {
    /// Wrap `coordinator` with a poll serialization lock.
    pub fn new(coordinator: Arc<TimingCoordinator>) -> Self {
        Self {
            coordinator,
            lock: Mutex::new(()),
            boundary_sync: None,
        }
    }

    /// Synchronize external boundaries on the same scope clock as `timer`
    /// while holding the poll lock.
    pub fn with_boundary_sync(mut self, boundary_sync: Arc<BoundarySyncPoller>) -> Self {
        self.boundary_sync = Some(boundary_sync);
        self
    }

    /// Read `timer` and advance the coordinator under the poll lock.
    pub fn advance_ticks(
        &self,
        timer: &dyn TimerSource,
        ns_per_tick: u64,
    ) -> RhetResult<TimingAdvance> {
        let _guard = self.lock.lock_or_recover();
        let ticks = timer.time_ticks();
        let advance = self.coordinator.advance_ticks(ticks, ns_per_tick)?;
        if let Some(boundary_sync) = &self.boundary_sync {
            boundary_sync.sync_to(ticks.saturating_mul(ns_per_tick))?;
        }
        Ok(advance)
    }
}

/// Serialized boundary sync handle for boot/free-running polling closures.
pub struct BoundarySyncPoller {
    handles: Vec<Arc<dyn BoundarySync>>,
    last_time_ns: Mutex<Option<u64>>,
}

impl BoundarySyncPoller {
    /// Collect boundary sync handles from a realized platform.
    pub fn new(platform: &rhetsim_realizer::Platform) -> Self {
        Self::from_handles(platform.boundary_sync_handles())
    }

    /// Build from explicit boundary sync handles.
    pub fn from_handles(handles: Vec<Arc<dyn BoundarySync>>) -> Self {
        Self {
            handles,
            last_time_ns: Mutex::new(None),
        }
    }

    /// Whether any armed boundary participates in time synchronization.
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    /// Sync every boundary to `time_ns`; repeated calls at the same time are
    /// no-ops.
    pub fn sync_to(&self, time_ns: u64) -> RhetResult<()> {
        if self.handles.is_empty() {
            return Ok(());
        }
        let mut last = self.last_time_ns.lock_or_recover();
        if *last == Some(time_ns) {
            return Ok(());
        }
        for handle in &self.handles {
            handle.sync(time_ns)?;
        }
        *last = Some(time_ns);
        Ok(())
    }

    /// Earliest pending boundary event time in nanoseconds.
    pub fn next_event_ns(&self) -> Option<u64> {
        self.handles
            .iter()
            .filter_map(|handle| handle.next_event_ns())
            .min()
    }
}
