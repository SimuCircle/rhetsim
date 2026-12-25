use super::*;

impl Session {
    /// Record a canonical timeline event at the current step/simulated time.
    pub fn record_event(&mut self, kind: &str, detail: impl Into<String>) -> Option<EventId> {
        self.record_with_active(kind, detail.into())
    }

    /// Record a canonical timeline event with an explicit correlation id.
    pub fn record_event_correlated(
        &mut self,
        kind: &str,
        correlation_id: &str,
        detail: impl Into<String>,
    ) -> Option<EventId> {
        self.record_timeline_event_inner(kind, Some(correlation_id), None, detail.into())
    }

    pub(super) fn record_timeline_event_inner(
        &self,
        kind: &str,
        correlation_id: Option<&str>,
        cause: Option<EventId>,
        detail: String,
    ) -> Option<EventId> {
        let time_ns = self.now_ns().or(self.last_sim_ns).unwrap_or(0);
        let step = self.step;
        let mut timeline = self.timeline.lock_or_recover();
        timeline.set_step(step);
        match (cause, correlation_id) {
            (Some(cause), Some(correlation_id)) => timeline
                .record_caused_correlated(
                    cause,
                    time_ns,
                    ClockDomain::Sim,
                    kind,
                    correlation_id,
                    detail,
                )
                .ok(),
            (Some(cause), None) => timeline
                .record_caused(cause, time_ns, ClockDomain::Sim, kind, detail)
                .ok(),
            (None, Some(correlation_id)) => Some(timeline.record_correlated(
                time_ns,
                ClockDomain::Sim,
                kind,
                correlation_id,
                detail,
            )),
            (None, None) => Some(timeline.record(time_ns, ClockDomain::Sim, kind, detail)),
        }
    }

    pub(super) fn record_with_active(&mut self, kind: &str, detail: String) -> Option<EventId> {
        let active = self.active_correlation.clone();
        match active {
            Some(active) => {
                self.record_timeline_event_inner(kind, Some(&active.id), active.parent, detail)
            }
            None => self.record_timeline_event_inner(kind, None, None, detail),
        }
    }

    pub(super) fn set_timeline_step(&self) {
        {
            let mut timeline = self.timeline.lock_or_recover();
            timeline.set_step(self.step);
        }
    }
}
