use super::*;

/// Bounded session event queue with drop/sequence counters.
#[derive(Default)]
pub(super) struct SessionEventBuffer {
    pub(super) events: VecDeque<SessionEvent>,
    pub(super) dropped: u64,
    pub(super) seq: u64,
}

impl Session {
    /// Drain control events.
    pub fn take_events(&mut self) -> Vec<SessionEvent> {
        self.event_buffer.events.drain(..).collect()
    }

    /// Borrow control events.
    pub fn events(&self) -> &VecDeque<SessionEvent> {
        &self.event_buffer.events
    }

    /// Number of session events dropped due to the bounded event buffer.
    pub fn events_dropped(&self) -> u64 {
        self.event_buffer.dropped
    }

    pub(super) fn push_event(
        &mut self,
        kind: &'static str,
        audience: Audience,
        request_id: Option<RequestId>,
        detail: Option<String>,
    ) {
        self.event_buffer.seq += 1;
        if self.event_buffer.events.len() >= MAX_SESSION_EVENTS {
            self.event_buffer.events.pop_front();
            self.event_buffer.dropped = self.event_buffer.dropped.saturating_add(1);
        }
        self.event_buffer.events.push_back(SessionEvent {
            seq: self.event_buffer.seq,
            step: self.step,
            audience,
            request_id,
            kind,
            detail,
        });
    }
}
