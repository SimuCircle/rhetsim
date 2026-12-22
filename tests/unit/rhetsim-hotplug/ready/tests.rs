use rhetsim_hotplug::{ReadyGate, ReadyPoll};

#[test]
fn ready_gate_latches_first_match_and_rearms_per_generation() {
    let mut gate = ReadyGate::new(0, 0x53435021, 3);
    gate.arm();
    assert_eq!(gate.generation(), 1);
    assert_eq!(gate.poll(|_| Ok(0)).unwrap(), ReadyPoll::Pending);
    assert_eq!(gate.poll(|_| Ok(0x53435021)).unwrap(), ReadyPoll::Ready);
    assert!(gate.is_latched());
    // Later level changes do not matter within the same generation.
    assert_eq!(gate.poll(|_| Ok(0)).unwrap(), ReadyPoll::Ready);
    gate.arm();
    assert_eq!(gate.generation(), 2);
    assert!(!gate.is_latched());
    assert_eq!(gate.poll(|_| Ok(0)).unwrap(), ReadyPoll::Pending);
}

#[test]
fn ready_gate_times_out_deterministically() {
    let mut gate = ReadyGate::new(2, 7, 2);
    gate.arm();
    assert_eq!(gate.poll(|_| Ok(0)).unwrap(), ReadyPoll::Pending);
    assert_eq!(gate.poll(|_| Ok(0)).unwrap(), ReadyPoll::Timeout);
}
