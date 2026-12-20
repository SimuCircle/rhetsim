use rhetsim_kit::trace::*;
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Default)]
struct Recording {
    events: Mutex<Vec<TraceEvent>>,
}

impl TraceSink for Recording {
    fn emit(&self, event: TraceEvent) {
        self.events.lock().expect("events").push(event);
    }
}

#[test]
fn sink_receives_structured_events() {
    let sink = Arc::new(Recording::default());
    let trace = Trace::with_sink("test-uart", sink.clone());
    assert!(trace.enabled());
    trace.event("mmio", "write THR 0x41");
    let events = sink.events.lock().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].target, "test-uart");
    assert_eq!(events[0].category, "mmio");
    assert_eq!(events[0].message, "write THR 0x41");
}
