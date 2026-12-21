use rhetsim_core::error::RhetError;
use rhetsim_core::qos::*;

#[test]
fn unconstrained_profile_has_zero_delay() {
    let model = DeterministicQos::new(QosProfile::unconstrained());
    let completions = model
        .plan(&[QosRequest::new(1, 64, 5), QosRequest::new(2, 128, 5)])
        .expect("plan");
    assert_eq!(completions.len(), 2);
    assert!(completions
        .iter()
        .all(|completion| completion.ready_ns == 5 && completion.service_ns == 0));
    assert_eq!(completions[0].id, 1);
    assert_eq!(completions[1].id, 2);
}

#[test]
fn bandwidth_and_latency_break_down_service_time() {
    let profile = QosProfile::new(8, 120, 0, QosArbitration::Fifo);
    assert_eq!(profile.transfer_ns(64), 8);
    assert_eq!(profile.transfer_ns(65), 9, "ceil(65 / 8) = 9");
    assert_eq!(profile.service_ns(64), 128);
    let model = DeterministicQos::new(profile);
    let completions = model.plan(&[QosRequest::new(7, 64, 10)]).expect("plan");
    assert_eq!(
        completions,
        vec![QosCompletion {
            id: 7,
            arrival_ns: 10,
            start_ns: 10,
            ready_ns: 138,
            latency_ns: 120,
            transfer_ns: 8,
            service_ns: 128,
            queue_delay_ns: 0,
        }]
    );
}

#[test]
fn fifo_queues_arrivals_and_reports_queue_delay() {
    let profile = QosProfile::new(10, 0, 0, QosArbitration::Fifo);
    let model = DeterministicQos::new(profile);
    let completions = model
        .plan(&[
            QosRequest::new(1, 100, 0), // 10 ns
            QosRequest::new(2, 50, 10), // arrives at completion time, starts at 10
            QosRequest::new(3, 20, 15), // queued behind #2 until 15+? #2 ready 15
        ])
        .expect("plan");
    assert_eq!(completions.len(), 3);
    assert_eq!(completions[0].id, 1);
    assert_eq!(completions[0].ready_ns, 10);
    assert_eq!(completions[1].id, 2);
    assert_eq!(completions[1].start_ns, 10);
    assert_eq!(completions[1].ready_ns, 15);
    assert_eq!(completions[2].id, 3);
    assert_eq!(completions[2].start_ns, 15);
    assert_eq!(completions[2].queue_delay_ns, 0);

    // Request 3 arrives strictly before the active completion at 10.
    let queued = model
        .plan(&[
            QosRequest::new(1, 100, 0), // 10 ns
            QosRequest::new(3, 20, 5),  // waiting
        ])
        .expect("plan");
    assert_eq!(queued[1].id, 3);
    assert_eq!(queued[1].start_ns, 10);
    assert_eq!(queued[1].queue_delay_ns, 5);
    assert_eq!(queued[1].ready_ns, 12);
}

#[test]
fn strict_priority_reorders_waiting_requests() {
    let profile = QosProfile::new(10, 0, 0, QosArbitration::StrictPriority);
    let model = DeterministicQos::new(profile);
    let completions = model
        .plan(&[
            QosRequest::new(1, 100, 0),            // active: ready 10
            QosRequest::new(2, 50, 1),             // low priority waiting
            QosRequest::new(3, 50, 2).priority(5), // high priority waiting
        ])
        .expect("plan");
    let ids: Vec<u64> = completions.iter().map(|completion| completion.id).collect();
    assert_eq!(ids, vec![1, 3, 2]);
    assert_eq!(completions[1].start_ns, 10);
    assert_eq!(completions[1].ready_ns, 15);
    assert_eq!(completions[2].start_ns, 15);
    assert_eq!(completions[2].ready_ns, 20);
    assert_eq!(completions[2].queue_delay_ns, 14);
}

#[test]
fn queue_depth_returns_busy_on_overflow() {
    let profile = QosProfile::new(10, 0, 1, QosArbitration::Fifo);
    let model = DeterministicQos::new(profile);
    // One active + one waiting is within the depth.
    assert!(model
        .plan(&[QosRequest::new(1, 100, 0), QosRequest::new(2, 10, 1),])
        .is_ok());
    // One active + two waiting exceeds depth 1.
    let error = model
        .plan(&[
            QosRequest::new(1, 100, 0),
            QosRequest::new(2, 10, 1),
            QosRequest::new(3, 10, 2),
        ])
        .expect_err("queue overflow");
    assert!(matches!(error, RhetError::Busy(_)), "{error}");
    assert!(error.to_string().contains("queue overflow"), "{error}");
}

#[test]
fn adapter_advances_deadlines_and_reports_completions() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    // 8 GB/s + 120 ns latency: 64 B => service 128 ns.
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
        8,
        120,
        0,
        QosArbitration::Fifo,
    ))));
    assert_eq!(adapter.next_event_ns(), None);
    let first = adapter.submit(64, 0).expect("submit");
    assert_eq!(first, 0);
    assert_eq!(adapter.next_event_ns(), Some(128));
    assert_eq!(adapter.take_events(), 0, "not advanced past the deadline");
    adapter.advance_ns(128).expect("advance");
    assert_eq!(adapter.take_events(), 1);
    assert_eq!(adapter.next_event_ns(), None);
    let completions = adapter.drain_completions();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].ready_ns, 128);
    assert_eq!(completions[0].latency_ns, 120);
    assert_eq!(completions[0].transfer_ns, 8);
    assert_eq!(completions[0].queue_delay_ns, 0);
    // Drain clears; a second drain is empty.
    assert!(adapter.drain_completions().is_empty());
}

#[test]
fn adapter_queues_fifo_requests_until_advanced() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
        10,
        0,
        0,
        QosArbitration::Fifo,
    ))));
    adapter.submit(100, 0).expect("first"); // ready at 10
    adapter.submit(50, 0).expect("second"); // ready at 15
    adapter.advance_ns(10).expect("advance");
    assert_eq!(adapter.take_events(), 1);
    let completions = adapter.drain_completions();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].id, 0);
    adapter.advance_ns(15).expect("advance");
    assert_eq!(adapter.take_events(), 1);
    let completions = adapter.drain_completions();
    assert_eq!(completions[0].id, 1);
    assert_eq!(completions[0].start_ns, 10);
    assert_eq!(completions[0].queue_delay_ns, 10);
    assert_eq!(completions[0].ready_ns, 15);
}

#[test]
fn adapter_matches_one_shot_plan_for_any_interleaving() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let profile = QosProfile::new(10, 0, 0, QosArbitration::StrictPriority);
    let requests = [
        (100u64, 0u8), // active, ready 10
        (50u64, 1u8),  // low priority waiting
        (50u64, 5u8),  // high priority waiting
    ];
    let model = DeterministicQos::new(profile);
    let one_shot: Vec<QosCompletion> = model
        .plan(
            &requests
                .iter()
                .enumerate()
                .map(|(index, (bytes, priority))| {
                    QosRequest::new(index as u64, *bytes, 0).priority(*priority)
                })
                .collect::<Vec<_>>(),
        )
        .expect("plan");
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(profile)));
    for (bytes, priority) in requests {
        adapter.submit(bytes, priority).expect("submit");
    }
    adapter.advance_ns(u64::MAX).expect("advance all");
    let incremental = adapter.drain_completions();
    assert_eq!(incremental, one_shot, "incremental == one-shot plan");
    assert_eq!(adapter.take_events(), 3);
}

#[test]
fn adapter_propagates_busy_on_queue_overflow() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
        10,
        0,
        1,
        QosArbitration::Fifo,
    ))));
    adapter.submit(100, 0).expect("active");
    adapter.submit(10, 0).expect("one waiting fits");
    let error = adapter.submit(10, 0).expect_err("overflow");
    assert!(matches!(error, RhetError::Busy(_)), "{error}");
    assert!(error.to_string().contains("queue overflow"), "{error}");
    // The rejected transaction was not admitted.
    assert_eq!(adapter.drain_completions().len(), 0);
    adapter.advance_ns(u64::MAX).expect("advance");
    assert_eq!(adapter.take_events(), 2);
}

#[test]
fn plan_is_deterministic_across_input_order_ties() {
    let profile = QosProfile::new(4, 10, 0, QosArbitration::StrictPriority);
    let model = DeterministicQos::new(profile);
    let requests = vec![
        QosRequest::new(1, 8, 0).priority(1),
        QosRequest::new(2, 8, 0).priority(9),
        QosRequest::new(3, 8, 0).priority(1),
    ];
    let first = model.plan(&requests).expect("plan");
    let second = model.plan(&requests).expect("plan");
    assert_eq!(first, second);
    let ids: Vec<u64> = first.iter().map(|completion| completion.id).collect();
    assert_eq!(ids, vec![2, 1, 3]);
}

#[test]
fn adapter_zero_service_strict_priority_emits_once_in_priority_order() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let profile = QosProfile::new(0, 0, 0, QosArbitration::StrictPriority);
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(profile)));
    // Two same-timestamp requests: higher priority wins the one-shot plan.
    adapter.submit(10, 1).expect("low priority");
    adapter.submit(10, 5).expect("high priority");
    assert_eq!(adapter.pending_len(), 2);
    adapter.advance_ns(0).expect("advance equal timestamp");
    assert_eq!(adapter.take_events(), 2);
    let completions = adapter.drain_completions();
    let ids: Vec<u64> = completions.iter().map(|completion| completion.id).collect();
    assert_eq!(ids, vec![1, 0]);
    assert_eq!(adapter.pending_len(), 0);
    assert_eq!(adapter.next_event_ns(), None);
    let one_shot = DeterministicQos::new(profile)
        .plan(&[
            QosRequest::new(0, 10, 0).priority(1),
            QosRequest::new(1, 10, 0).priority(5),
        ])
        .expect("one-shot plan");
    assert_eq!(completions, one_shot);
}

#[test]
fn adapter_drain_processes_due_completions_at_current_time() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let adapter =
        TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::unconstrained())));
    adapter.submit(8, 0).expect("submit");
    assert_eq!(adapter.next_event_ns(), Some(0));
    let completions = adapter.drain_completions();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].ready_ns, 0);
    assert_eq!(adapter.take_events(), 1);
    assert_eq!(adapter.pending_len(), 0);
    assert_eq!(adapter.next_event_ns(), None);
}

#[test]
fn adapter_does_not_duplicate_or_drop_after_emitting_zero_service_completion() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let profile = QosProfile::new(0, 0, 0, QosArbitration::StrictPriority);
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(profile)));
    adapter.submit(8, 0).expect("first");
    let first = adapter.drain_completions();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].id, 0);
    assert_eq!(adapter.take_events(), 1);
    adapter.submit(8, 5).expect("second");
    assert_eq!(adapter.take_events(), 1, "only the second is still due");
    let second = adapter.drain_completions();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].id, 1);
    assert_eq!(adapter.pending_len(), 0);
}

#[test]
fn adapter_prunes_completed_history_and_respects_queue_depth() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let profile = QosProfile::new(10, 0, 1, QosArbitration::Fifo);
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(profile)));
    let mut now = 0u64;
    for id in 0..256u64 {
        adapter.submit(10, 0).expect("active");
        adapter.submit(10, 0).expect("one waiting fits");
        assert!(
            matches!(adapter.submit(10, 0), Err(RhetError::Busy(_))),
            "third pending request must overflow depth 1"
        );
        now += 2;
        adapter.advance_ns(now).expect("advance both");
        let completions = adapter.drain_completions();
        assert_eq!(completions.len(), 2, "iteration {id}");
        assert_eq!(adapter.pending_len(), 0);
        assert_eq!(adapter.next_event_ns(), None);
    }
}

#[test]
fn adapter_submit_with_runs_callback_outside_lock_and_rolls_back_failure() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
        10,
        0,
        1,
        QosArbitration::Fifo,
    ))));
    let (id, value) = adapter
        .submit_with(64, 0, || {
            // Re-entering adapter state from the callback must not deadlock.
            assert_eq!(adapter.now_ns(), 0);
            assert_eq!(adapter.pending_len(), 0);
            Ok(7)
        })
        .expect("callback submit");
    assert_eq!((id, value), (0, 7));

    let error = adapter
        .submit_with(10, 0, || {
            Err::<(), _>(RhetError::Internal("injected failure".into()))
        })
        .expect_err("action failure");
    assert!(error.to_string().contains("injected failure"), "{error}");

    // The failed action released its reservation and consumed no request id.
    let id = adapter.submit(10, 0).expect("one waiting request fits");
    assert_eq!(id, 1);
    assert!(matches!(adapter.submit(10, 0), Err(RhetError::Busy(_))));
    adapter.advance_ns(u64::MAX).expect("advance");
    let completions = adapter.drain_completions();
    assert_eq!(
        completions.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![0, 1]
    );
}

#[test]
fn adapter_rejects_backwards_time() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    let adapter =
        TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::unconstrained())));
    adapter.advance_ns(10).expect("forward advance");
    let error = adapter.advance_ns(9).expect_err("backwards time");
    assert!(error.to_string().contains("backwards"), "{error}");
    assert!(adapter.validate_advance(9).is_err());
    assert!(adapter.validate_advance(10).is_ok());
    assert_eq!(adapter.now_ns(), 10);
}
