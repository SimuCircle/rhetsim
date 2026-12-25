//! Timed event-driven scheduler path and automatic SyncBus wiring.

use super::{Scheduler, SchedulerState, SchedulerStats, ScopedUnit};
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::sync_bus::SyncBus;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::ClockDomain;
use rhetsim_core::unit::UnitId;
use rhetsim_kit::ExecutionScope;
use std::collections::HashSet;
use std::sync::Arc;

impl Scheduler {
    pub(super) fn any_clocked_bus_timed(&self) -> bool {
        self.sync_buses.iter().any(|scoped| {
            self.scope_is_clocked(scoped.scope) && scoped.bus.has_timed_participants()
        })
    }

    pub(super) fn has_timed_units(&mut self) -> RhetResult<bool> {
        for scoped in &self.units {
            if !self.scope_is_clocked(scoped.scope) {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            if let Some(model) = unit.capability_mut::<rhetsim_kit::unit::TimingModelCapability>() {
                if model.timing_kind() != TimingKind::Untimed {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn ensure_auto_buses(&mut self, quantum_ns: u64) -> RhetResult<()> {
        let scopes: Vec<u32> = self
            .scopes
            .iter()
            .filter(|handle| handle.state().is_clocked())
            .map(|handle| handle.id())
            .collect();

        for scope in scopes {
            if self.auto_sync_buses.contains_key(&scope) {
                continue;
            }
            let explicit_timed = self
                .sync_buses
                .iter()
                .any(|bus| bus.scope == scope && bus.bus.has_timed_participants());
            if explicit_timed {
                continue;
            }

            let explicit_ids: HashSet<UnitId> = self
                .sync_buses
                .iter()
                .filter(|bus| bus.scope == scope)
                .flat_map(|bus| bus.bus.participants.iter().map(|part| part.unit_id.clone()))
                .collect();
            let mut timed_units = Vec::new();
            for scoped in &self.units {
                if scoped.scope != scope {
                    continue;
                }
                let timed = {
                    let mut unit = scoped.unit.lock_or_recover();
                    let id = unit.id().clone();
                    if explicit_ids.contains(&id) {
                        false
                    } else {
                        unit.capability_mut::<rhetsim_kit::unit::TimingModelCapability>()
                            .map(|model| model.timing_kind() != TimingKind::Untimed)
                            .unwrap_or(false)
                    }
                };
                if timed {
                    timed_units.push(Arc::clone(&scoped.unit));
                }
            }
            if timed_units.is_empty() {
                continue;
            }

            let id = if scope == 0 {
                "scheduler-sync".to_string()
            } else {
                format!("scheduler-sync-{scope}")
            };
            let mut bus = SyncBus::new(id, quantum_ns);
            for unit in timed_units {
                bus.add_unit(unit);
            }
            bus.set_timeline(self.timeline.clone());
            self.auto_sync_buses.insert(scope, bus);
        }
        Ok(())
    }

    /// Record a canonical scheduler lifecycle event at the current time.
    pub(super) fn record(&self, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            {
                let mut timeline = timeline.lock_or_recover();
                timeline.record(self.now_ns(), ClockDomain::Sim, kind, detail);
            }
        }
    }

    /// Record slice/quantum scheduling telemetry outside the canonical digest.
    pub(super) fn record_observed(&self, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            {
                let mut timeline = timeline.lock_or_recover();
                timeline.record_observed(self.now_ns(), ClockDomain::Sim, kind, detail);
            }
        }
    }

    fn max_clocked_bus_time(&self) -> u64 {
        self.sync_buses
            .iter()
            .filter(|scoped| self.scope_is_clocked(scoped.scope))
            .map(|scoped| scoped.bus.current_time_ns())
            .chain(
                self.auto_sync_buses
                    .iter()
                    .filter(|(scope, _)| self.scope_is_clocked(**scope))
                    .map(|(_, bus)| bus.current_time_ns()),
            )
            .max()
            .unwrap_or(0)
    }

    fn next_clocked_event(&self) -> Option<u64> {
        self.sync_buses
            .iter()
            .filter(|scoped| self.scope_is_clocked(scoped.scope))
            .filter_map(|scoped| scoped.bus.next_event_ns())
            .chain(
                self.auto_sync_buses
                    .iter()
                    .filter(|(scope, _)| self.scope_is_clocked(**scope))
                    .filter_map(|(_, bus)| bus.next_event_ns()),
            )
            .min()
    }

    fn advance_clocked_buses(&mut self, target: u64) -> RhetResult<()> {
        let scopes = &self.scopes;
        for scoped in &mut self.sync_buses {
            if scopes
                .iter()
                .find(|handle| handle.id() == scoped.scope)
                .is_some_and(|handle| handle.state().is_clocked())
                && scoped.bus.current_time_ns() <= target
            {
                scoped.bus.advance_to(target)?;
            }
        }
        for (scope, bus) in &mut self.auto_sync_buses {
            if scopes
                .iter()
                .find(|handle| handle.id() == *scope)
                .is_some_and(|handle| handle.state().is_clocked())
                && bus.current_time_ns() <= target
            {
                bus.advance_to(target)?;
            }
        }
        Ok(())
    }

    pub(super) fn run_event_driven<F>(
        &mut self,
        total_ns: u64,
        quantum_ns: u64,
        stop: &mut F,
    ) -> RhetResult<SchedulerStats>
    where
        F: FnMut() -> bool,
    {
        if self.state == SchedulerState::Terminated {
            return Ok(SchedulerStats {
                total_ns_elapsed: 0,
                quanta_executed: 0,
                units_count: self.units.len(),
            });
        }
        self.state = SchedulerState::Running;
        let start = self.now_ns().max(self.max_clocked_bus_time());
        self.advance_clocked_buses(start)?;
        self.clock.set_now_ns(start);
        let deadline = start.saturating_add(total_ns);

        // Clone the handle so per-step recording does not borrow all of `self`
        // while the SyncBus fields are mutably borrowed.
        let timeline = self.timeline.clone();
        let record = move |time_ns: u64, kind: &str, detail: String| {
            if let Some(timeline) = &timeline {
                {
                    let mut timeline = timeline.lock_or_recover();
                    timeline.record_observed(time_ns, ClockDomain::Sim, kind, detail);
                }
            }
        };

        let mut events = 0u64;
        let mut idle = 0u32;
        while self.now_ns() < deadline {
            if stop() {
                break;
            }
            let now = self.now_ns();
            let target = match self.next_clocked_event() {
                Some(event) if event > now => event.min(deadline),
                Some(_) => now,
                None => deadline,
            };

            if target > now {
                let remaining = target - now;
                let stepped = Self::step_untimed_units(
                    &self.units,
                    &self.scopes,
                    quantum_ns,
                    remaining,
                    stop,
                )?;
                let reached = now.saturating_add(stepped);
                if stepped > 0 {
                    self.advance_clocked_buses(reached)?;
                    self.clock.set_now_ns(reached);
                    record(
                        reached,
                        "scheduler.advance",
                        format!("from={now} to={reached}"),
                    );
                    events += 1;
                    idle = 0;
                }
                if stepped < remaining {
                    // A stop request arrived while stepping untimed units;
                    // end at the last completed quantum boundary instead of
                    // overrunning to the event target or deadline.
                    break;
                }
            } else {
                self.advance_clocked_buses(now)?;
                record(now, "scheduler.event", format!("due={now}"));
                events += 1;
                idle += 1;
                if idle > 1024 {
                    self.state = SchedulerState::Idle;
                    return Err(RhetError::Internal(format!(
                        "scheduler: timed participant made no progress at {now} ns"
                    )));
                }
            }
        }

        // A stop request ends the run at the last completed event/time, not
        // at the original deadline; advancing buses to the deadline here
        // would fire device completions after poweroff/reset/session stop.
        let end = self.now_ns().min(deadline);
        self.advance_clocked_buses(end)?;
        self.clock.set_now_ns(end);
        self.state = SchedulerState::Idle;
        Ok(SchedulerStats {
            total_ns_elapsed: end.saturating_sub(start),
            quanta_executed: events,
            units_count: self.units.len(),
        })
    }

    /// Step untimed executable units in running scopes up to `budget`.
    ///
    /// `stop` is polled at each quantum boundary; the return value is the
    /// amount of budget actually stepped, which may be less than `budget`
    /// when a stop request interrupts the interval.
    fn step_untimed_units(
        units: &[ScopedUnit],
        scopes: &[ExecutionScope],
        quantum_ns: u64,
        budget: u64,
        stop: &mut dyn FnMut() -> bool,
    ) -> RhetResult<u64> {
        if budget == 0 {
            return Ok(0);
        }

        let executes = |scope: u32| {
            scopes
                .iter()
                .find(|handle| handle.id() == scope)
                .is_some_and(|handle| handle.state().is_executing())
        };
        let mut has_untimed = false;
        for scoped in units {
            if !executes(scoped.scope) {
                continue;
            }
            let mut unit = scoped.unit.lock_or_recover();
            let timed = unit
                .capability_mut::<rhetsim_kit::unit::TimingModelCapability>()
                .map(|model| model.timing_kind() != TimingKind::Untimed)
                .unwrap_or(false);
            if !timed
                && unit
                    .capability_mut::<rhetsim_kit::unit::ExecutionBackendCapability>()
                    .is_some()
            {
                has_untimed = true;
                break;
            }
        }
        if !has_untimed {
            return Ok(budget);
        }

        let quantum = quantum_ns.max(1);
        let mut remaining = budget;
        let mut stepped = 0;
        while remaining > 0 {
            if stop() {
                break;
            }
            let chunk = remaining.min(quantum);
            for scoped in units {
                if !executes(scoped.scope) {
                    continue;
                }
                let mut unit = scoped.unit.lock_or_recover();
                let timed = unit
                    .capability_mut::<rhetsim_kit::unit::TimingModelCapability>()
                    .map(|model| model.timing_kind() != TimingKind::Untimed)
                    .unwrap_or(false);
                if timed {
                    continue;
                }
                if let Some(backend) =
                    unit.capability_mut::<rhetsim_kit::unit::ExecutionBackendCapability>()
                {
                    backend.exec(chunk)?;
                }
            }
            remaining -= chunk;
            stepped += chunk;
        }
        Ok(stepped)
    }
}
