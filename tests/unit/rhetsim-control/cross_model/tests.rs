use rhetsim_control::cross_model::*;
use rhetsim_kit::conformance::CanonicalEventKind;
use rhetsim_kit::TraceEvent;
use rhetsim_kit::TraceSink;
use std::sync::Arc;

#[test]
fn recorder_translates_canonical_categories_only() {
    let recorder = CanonicalEventRecorder::new();
    let sink: &dyn TraceSink = &recorder;
    sink.emit(TraceEvent {
        target: "kpu0".to_string(),
        category: "dma".to_string(),
        message: "complete job=1".to_string(),
    });
    sink.emit(TraceEvent {
        target: "plic0".to_string(),
        category: "irq".to_string(),
        message: "raise 1".to_string(),
    });
    sink.emit(TraceEvent {
        target: "kpu0".to_string(),
        category: "debug".to_string(),
        message: "ignored".to_string(),
    });
    let events = recorder.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, CanonicalEventKind::Dma);
    assert_eq!(events[1].kind, CanonicalEventKind::Irq);
    assert!(!recorder.is_empty());
}

#[test]
fn fanout_reaches_every_sink() {
    let first = Arc::new(CanonicalEventRecorder::new());
    let second = Arc::new(CanonicalEventRecorder::new());
    let fanout = FanoutTraceSink::new(vec![
        Arc::clone(&first) as Arc<dyn TraceSink>,
        Arc::clone(&second) as Arc<dyn TraceSink>,
    ]);
    fanout.emit(TraceEvent {
        target: "dev0".to_string(),
        category: "dma".to_string(),
        message: "complete job=1".to_string(),
    });
    assert_eq!(first.events().len(), 1);
    assert_eq!(second.events().len(), 1);
    assert_eq!(second.events()[0].kind, CanonicalEventKind::Dma);
}
