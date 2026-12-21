use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::backend::timing::TimingModel;
use rhetsim_core::bus::sync_bus::*;
use rhetsim_core::checker::Checker;
use rhetsim_core::error::RhetResult;
use rhetsim_core::unit::Unit;
use rhetsim_core::unit::UnitId;
use std::sync::Arc;
use std::sync::Mutex;

struct MockTiming {
    next: Option<u64>,
    advances: Arc<Mutex<Vec<u64>>>,
    kind: TimingKind,
}

impl TimingModel for MockTiming {
    fn next_event_ns(&self) -> Option<u64> {
        self.next
    }

    fn advance(&mut self, now_ns: u64) -> RhetResult<()> {
        self.advances
            .lock()
            .expect("advance log poisoned")
            .push(now_ns);
        if self.next == Some(now_ns) {
            self.next = None;
        }
        Ok(())
    }

    fn timing_kind(&self) -> TimingKind {
        self.kind
    }
}

struct TimedUnit {
    id: UnitId,
    timing: MockTiming,
}

impl TimedUnit {
    fn new(id: &str, next: Option<u64>, advances: Arc<Mutex<Vec<u64>>>) -> Self {
        Self {
            id: UnitId::new(id),
            timing: MockTiming {
                next,
                advances,
                kind: TimingKind::Loose,
            },
        }
    }

    fn untimed(id: &str) -> Self {
        Self {
            id: UnitId::new(id),
            timing: MockTiming {
                next: None,
                advances: Arc::new(Mutex::new(Vec::new())),
                kind: TimingKind::Untimed,
            },
        }
    }
}

impl Unit for TimedUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "timed-mock"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    TimedUnit {
        timing_model: |this| {
            Some(&mut this.timing)
        },
    }
}

#[test]
fn next_event_is_the_minimum_across_participants() {
    let mut bus = SyncBus::new("sync-test", 5);
    let log_a = Arc::new(Mutex::new(Vec::new()));
    let log_b = Arc::new(Mutex::new(Vec::new()));
    bus.add_unit(Arc::new(Mutex::new(
        Box::new(TimedUnit::new("a", Some(10), Arc::clone(&log_a))) as Box<dyn Unit>,
    )));
    bus.add_unit(Arc::new(Mutex::new(
        Box::new(TimedUnit::new("b", Some(25), Arc::clone(&log_b))) as Box<dyn Unit>,
    )));

    assert!(bus.has_timed_participants());
    assert_eq!(bus.next_event_ns(), Some(10));

    bus.advance_to(10).expect("advance to 10");
    assert_eq!(bus.next_event_ns(), Some(25));
    assert_eq!(*log_a.lock().expect("log a"), vec![10]);
    assert_eq!(*log_b.lock().expect("log b"), vec![10]);

    bus.advance_to(25).expect("advance to 25");
    assert_eq!(bus.next_event_ns(), None);
    assert_eq!(*log_a.lock().expect("log a"), vec![10, 25]);
    assert_eq!(*log_b.lock().expect("log b"), vec![10, 25]);
}

#[test]
fn run_until_follows_event_times() {
    let mut bus = SyncBus::new("sync-run", 5);
    let log_a = Arc::new(Mutex::new(Vec::new()));
    let log_b = Arc::new(Mutex::new(Vec::new()));
    bus.add_unit(Arc::new(Mutex::new(
        Box::new(TimedUnit::new("a", Some(10), Arc::clone(&log_a))) as Box<dyn Unit>,
    )));
    bus.add_unit(Arc::new(Mutex::new(
        Box::new(TimedUnit::new("b", Some(25), Arc::clone(&log_b))) as Box<dyn Unit>,
    )));

    let mut times = vec![bus.current_time_ns()];
    while bus.current_time_ns() < 30 {
        let next = bus.next_event_ns().unwrap_or(30);
        bus.advance_to(next).expect("advance");
        times.push(bus.current_time_ns());
    }

    assert_eq!(times, vec![0, 10, 25, 30]);
    assert_eq!(bus.current_time_ns(), 30);
}

#[test]
fn untimed_participants_do_not_drive_events() {
    let mut bus = SyncBus::new("sync-untimed", 5);
    bus.add_unit(Arc::new(Mutex::new(
        Box::new(TimedUnit::untimed("u")) as Box<dyn Unit>
    )));

    assert!(!bus.has_timed_participants());
    assert_eq!(bus.next_event_ns(), None);
}

#[test]
fn tick_advances_bound_participants() {
    let mut bus = SyncBus::new("sync-tick", 7);
    let advances = Arc::new(Mutex::new(Vec::new()));
    bus.add_unit(Arc::new(Mutex::new(
        Box::new(TimedUnit::new("tick", None, Arc::clone(&advances))) as Box<dyn Unit>,
    )));

    assert_eq!(bus.tick().expect("tick"), 7);
    assert_eq!(bus.current_time_ns(), 7);
    assert_eq!(*advances.lock().expect("advances"), vec![7]);
}

struct OrderTiming {
    name: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl TimingModel for OrderTiming {
    fn next_event_ns(&self) -> Option<u64> {
        None
    }

    fn advance(&mut self, _now_ns: u64) -> RhetResult<()> {
        self.log.lock().expect("order log poisoned").push(self.name);
        Ok(())
    }

    fn timing_kind(&self) -> TimingKind {
        TimingKind::Loose
    }
}

struct OrderUnit {
    id: UnitId,
    timing: OrderTiming,
}

impl Unit for OrderUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "order-mock"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    OrderUnit {
        timing_model: |this| {
            Some(&mut this.timing)
        },
    }
}

fn order_unit(name: &'static str, log: Arc<Mutex<Vec<&'static str>>>) -> Arc<Mutex<Box<dyn Unit>>> {
    Arc::new(Mutex::new(Box::new(OrderUnit {
        id: UnitId::new(name),
        timing: OrderTiming { name, log },
    }) as Box<dyn Unit>))
}

#[test]
fn participants_advance_in_deterministic_insertion_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SyncBus::new("order", 1);
    bus.add_unit(order_unit("a", Arc::clone(&log)));
    bus.add_unit(order_unit("b", Arc::clone(&log)));
    bus.add_unit(order_unit("c", Arc::clone(&log)));

    bus.advance_to(1).expect("advance");
    assert_eq!(*log.lock().expect("order log"), vec!["a", "b", "c"]);
}

#[test]
fn advance_rejects_backwards_time() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SyncBus::new("monotonic", 1);
    bus.add_unit(order_unit("a", log));
    bus.advance_to(10).expect("forward");
    assert!(bus.advance_to(9).is_err());
    assert_eq!(bus.current_time_ns(), 10);
}

#[test]
fn backwards_time_is_a_checker_violation() {
    use rhetsim_core::checker::{CheckerMode, MemChecker};
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    let mut bus = SyncBus::new("checked", 1);
    bus.set_checker(checker.clone());
    bus.advance_to(10).expect("forward");
    assert!(bus.advance_to(9).is_err());
    let violations = checker.violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].rule, "timing_backwards");
    assert_eq!(violations[0].addr, 9);
}

#[test]
fn advance_records_timeline_events() {
    use rhetsim_core::time::Timeline;
    let timeline = Timeline::handle(0);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SyncBus::new("timeline", 1);
    bus.set_timeline(Some(Arc::clone(&timeline)));
    bus.add_unit(order_unit("a", log));
    bus.advance_to(5).expect("advance 5");
    bus.advance_to(10).expect("advance 10");

    let timeline = timeline.lock().expect("timeline");
    assert_eq!(timeline.len(), 2);
    assert!(timeline.is_monotonic());
    assert!(timeline
        .events()
        .iter()
        .all(|event| event.kind == "sync.advance"));
    assert_eq!(timeline.events()[1].time_ns, 10);
}

struct RejectTiming {
    reject_at: u64,
}

impl TimingModel for RejectTiming {
    fn next_event_ns(&self) -> Option<u64> {
        None
    }

    fn validate_advance(&self, now_ns: u64) -> RhetResult<()> {
        if now_ns == self.reject_at {
            Err(rhetsim_core::error::RhetError::Internal(
                "injected validation failure".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn advance(&mut self, _now_ns: u64) -> RhetResult<()> {
        panic!("advance must not run after a validation failure");
    }

    fn timing_kind(&self) -> TimingKind {
        TimingKind::Loose
    }
}

struct RejectUnit {
    id: UnitId,
    timing: RejectTiming,
}

impl Unit for RejectUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "reject-mock"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    RejectUnit {
        timing_model: |this| {
            Some(&mut this.timing)
        },
    }
}

#[test]
fn validation_failure_does_not_partially_advance_participants() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SyncBus::new("atomic", 1);
    bus.add_unit(order_unit("a", Arc::clone(&log)));
    bus.add_unit(Arc::new(Mutex::new(Box::new(RejectUnit {
        id: UnitId::new("reject"),
        timing: RejectTiming { reject_at: 5 },
    }) as Box<dyn Unit>)));

    assert!(bus.advance_to(5).is_err());
    assert_eq!(bus.current_time_ns(), 0);
    assert!(log.lock().expect("advance log poisoned").is_empty());
}
