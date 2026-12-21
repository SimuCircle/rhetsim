use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::timing_coordinator::*;
use rhetsim_core::error::RhetResult;
use rhetsim_core::unit::UnitId;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

struct MockTiming {
    deadline_ns: AtomicU64,
    events: AtomicU32,
    advanced_to: AtomicU64,
}

impl MockTiming {
    fn new(deadline_ns: u64) -> Arc<Self> {
        Arc::new(Self {
            deadline_ns: AtomicU64::new(deadline_ns),
            events: AtomicU32::new(0),
            advanced_to: AtomicU64::new(0),
        })
    }
}

impl SharedTimingModel for MockTiming {
    fn next_event_ns(&self) -> Option<u64> {
        let deadline = self.deadline_ns.load(Ordering::SeqCst);
        (deadline > 0).then_some(deadline)
    }

    fn advance_ns(&self, now_ns: u64) -> RhetResult<()> {
        self.advanced_to.store(now_ns, Ordering::SeqCst);
        let deadline = self.deadline_ns.load(Ordering::SeqCst);
        if deadline > 0 && now_ns >= deadline {
            self.deadline_ns.store(0, Ordering::SeqCst);
            self.events.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn timing_kind(&self) -> TimingKind {
        TimingKind::Loose
    }

    fn take_events(&self) -> u32 {
        self.events.swap(0, Ordering::SeqCst)
    }
}

#[test]
fn coordinator_advances_to_the_earliest_event_and_counts_events() {
    let coordinator = TimingCoordinator::new("test");
    let first = MockTiming::new(100);
    let second = MockTiming::new(250);
    coordinator
        .add_model(UnitId::new("first"), "mock", first.clone())
        .expect("add first");
    coordinator
        .add_model(UnitId::new("second"), "mock", second.clone())
        .expect("add second");
    assert_eq!(coordinator.next_event_ns(), Some(100));
    let advance = coordinator.advance_to(100).expect("advance");
    assert_eq!(advance.events, 1);
    assert_eq!(first.advanced_to.load(Ordering::SeqCst), 100);
    assert_eq!(first.take_events(), 0, "event was taken by the bus");
    assert_eq!(coordinator.next_event_ns(), Some(250));
    let advance = coordinator.advance_ticks(3, 100).expect("advance ticks");
    assert_eq!(advance.to_ns, 300);
    assert_eq!(advance.events, 1);
    assert_eq!(second.advanced_to.load(Ordering::SeqCst), 300);
    assert_eq!(coordinator.next_event_ns(), None);
}

#[test]
fn coordinator_rejects_time_going_backwards() {
    let coordinator = TimingCoordinator::new("test");
    coordinator
        .add_model(UnitId::new("first"), "mock", MockTiming::new(100))
        .expect("add");
    coordinator.advance_to(200).expect("advance");
    assert!(coordinator.advance_to(150).is_err());
}
