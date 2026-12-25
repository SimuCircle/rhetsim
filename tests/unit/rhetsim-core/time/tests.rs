use rhetsim_core::time::*;

#[test]
fn virtual_clock_is_monotonic() {
    let mut clock = VirtualClock::new();
    assert_eq!(clock.advance_by(10), 10);
    assert_eq!(clock.advance_to(25).expect("forward"), 15);
    assert!(clock.advance_to(24).is_err());
    assert_eq!(clock.now_ns(), 25);
    assert_eq!(clock.elapsed_since(10), 15);
}

#[test]
fn host_bridge_maps_with_scale() {
    let bridge = HostTimeBridge::with_scale(1_000, 2, 1);
    assert_eq!(bridge.sim_time_for(0), 1_000);
    assert_eq!(bridge.sim_time_for(50), 1_100);
    let (host, sim) = bridge.observe();
    assert!(sim >= host, "1:2 scale must map at least 1:1");
}

#[test]
fn timeline_is_deterministic_and_orders_causes() {
    let mut timeline = Timeline::new(7);
    let start = timeline.record(0, ClockDomain::Sim, "run.start", "seed=7");
    let advance = timeline
        .record_caused(start, 10, ClockDomain::Sim, "run.advance", "to=10")
        .expect("causal advance");
    timeline
        .record_caused(advance, 20, ClockDomain::Sim, "run.event", "kind=x")
        .expect("causal event");
    timeline.record_observed(25, ClockDomain::KvmHost, "host.sample", "host=xx");

    let jsonl = timeline.to_jsonl();
    assert!(jsonl.contains("\"seed\":7"));
    assert!(jsonl.contains("\"cause\":"));
    assert!(jsonl.contains("\"observed\":true"));
    assert!(timeline.is_monotonic());

    let mut again = Timeline::new(7);
    let start2 = again.record(0, ClockDomain::Sim, "run.start", "seed=7");
    let advance2 = again
        .record_caused(start2, 10, ClockDomain::Sim, "run.advance", "to=10")
        .expect("causal advance");
    again
        .record_caused(advance2, 20, ClockDomain::Sim, "run.event", "kind=x")
        .expect("causal event");
    again.record_observed(25, ClockDomain::KvmHost, "host.sample", "host=xx");

    assert_eq!(jsonl, again.to_jsonl());
    assert_eq!(timeline.canonical_digest(), again.canonical_digest());
}

#[test]
fn observed_events_do_not_change_the_digest() {
    let mut base = Timeline::new(3);
    base.record(0, ClockDomain::Sim, "run.start", "");
    let baseline = base.canonical_digest();

    let mut observed = Timeline::new(3);
    observed.record(0, ClockDomain::Sim, "run.start", "");
    observed.record_observed(5, ClockDomain::KvmHost, "host.sample", "x");
    assert_eq!(baseline, observed.canonical_digest());
    assert_ne!(baseline, Timeline::new(4).canonical_digest());
}

#[test]
fn cross_domain_samples_must_be_monotonic() {
    let mut timeline = Timeline::new(0);
    timeline
        .record_domain_sample(0, ClockDomain::Inner, 100, "inner.sample", "")
        .expect("first sample");
    timeline
        .record_domain_sample(10, ClockDomain::Inner, 150, "inner.sample", "")
        .expect("forward sample");
    assert!(timeline
        .record_domain_sample(20, ClockDomain::Inner, 149, "inner.sample", "")
        .is_err());
    assert!(timeline.domain_monotonic(ClockDomain::Inner));
    assert!(timeline
        .record_caused(99, 30, ClockDomain::Sim, "bad.cause", "")
        .is_err());
}

#[test]
fn global_time_order_is_checked() {
    let mut timeline = Timeline::new(0);
    timeline.record(10, ClockDomain::Sim, "a", "");
    timeline.record(5, ClockDomain::Sim, "b", "");
    assert!(!timeline.is_monotonic());
}

#[test]
fn canonical_and_observed_layers_are_separated() {
    let mut timeline = Timeline::new(5);
    timeline.set_step(2);
    let command =
        timeline.record_correlated(10, ClockDomain::Sim, "control.command", "cmd-1", "name=run");
    timeline.set_step(3);
    let child = timeline
        .record_caused_correlated(
            command,
            20,
            ClockDomain::Sim,
            "session.state",
            "cmd-1",
            "state=running",
        )
        .expect("caused event");
    timeline.record_observed(25, ClockDomain::Host, "host.sample", "host=1");

    let canonical = timeline.canonical_events();
    assert_eq!(canonical.len(), 2);
    assert_eq!(canonical[0].id, command);
    assert_eq!(canonical[0].step, 2);
    assert_eq!(canonical[0].correlation_id.as_deref(), Some("cmd-1"));
    assert_eq!(canonical[1].id, child);
    assert_eq!(canonical[1].step, 3);
    assert_eq!(canonical[1].cause, Some(command));
    let observed = timeline.observed_events();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].domain, ClockDomain::Host);

    let digest = timeline.canonical_sha256();
    assert!(digest.starts_with("sha256:"));
    let jsonl = timeline.to_jsonl();
    assert!(jsonl.contains("\"schema_version\":1"));
    assert!(jsonl.contains("\"canonical_digest\":\"sha256:"));
    assert!(jsonl.contains("\"correlation_id\":\"cmd-1\""));
    assert!(jsonl.contains("\"parent_id\":1"));
    assert!(jsonl.contains("\"step\":3"));
    assert!(jsonl.contains("\"observed\":true"));

    timeline.record_observed(25, ClockDomain::Host, "host.sample", "host=2");
    assert_eq!(digest, timeline.canonical_sha256());
    assert_ne!(digest, Timeline::new(6).canonical_sha256());
}

#[test]
fn events_sort_by_step_then_sequence() {
    let mut timeline = Timeline::new(0);
    timeline.set_step(2);
    timeline.record(10, ClockDomain::Sim, "second.step", "");
    timeline.set_step(1);
    timeline.record(20, ClockDomain::Sim, "first.step", "");
    let ordered: Vec<&str> = timeline
        .events_in_order()
        .iter()
        .map(|event| event.kind.as_str())
        .collect();
    assert_eq!(ordered, vec!["first.step", "second.step"]);
    assert_eq!(timeline.last_time_ns(), 20);
}

#[test]
fn timeline_caps_events_and_counts_truncation() {
    let mut timeline = Timeline::with_max_events(11, 3);
    assert_eq!(timeline.max_events(), 3);
    for index in 0..3u64 {
        timeline.record(index, ClockDomain::Sim, "event", format!("n={index}"));
    }
    let last = timeline.record(3, ClockDomain::Sim, "event", "n=3");
    let child = timeline
        .record_caused(last, 4, ClockDomain::Sim, "child", "from-dropped")
        .expect("causal event after cap");
    assert_eq!(last, 4);
    assert_eq!(child, 5);
    assert_eq!(timeline.len(), 3);
    assert_eq!(timeline.truncated(), 2);
    let summary = timeline.summary();
    assert_eq!(summary.events, 3);
    assert_eq!(summary.truncated, 2);
    let jsonl = timeline.to_jsonl();
    assert!(jsonl.contains("\"max_events\":3"), "{jsonl}");
    assert!(jsonl.contains("\"truncated\":2"), "{jsonl}");
    assert_eq!(timeline.last_time_ns(), 4);
}
