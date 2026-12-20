use rhetsim_core::time::ClockDomain;
use rhetsim_kit::clock::*;

#[test]
fn clock_is_manual_and_monotonic() {
    let clock = Clock::manual();
    assert_eq!(clock.now_ns(), 0);
    assert_eq!(clock.advance_by(10), 10);
    assert_eq!(clock.advance_to(25).expect("advance"), 25);
    assert!(clock.advance_to(20).is_err());
    let clone = clock.clone();
    clone.advance_by(5);
    assert_eq!(clock.now_ns(), 30);
}
#[test]
fn domain_clock_scales_relative_to_scope() {
    let clock = DomainClock::new(ClockDomain::Sim, 1, 2, Some(100_000_000));
    assert_eq!(clock.scope_clock(), ClockDomain::Sim);
    assert_eq!(clock.ratio(), (1, 2));
    assert_eq!(clock.frequency_hz(), Some(100_000_000));
    assert_eq!(clock.local_ns(1_000), 500);
    let zero = DomainClock::new(ClockDomain::Sim, 0, 0, None);
    assert_eq!(zero.ratio(), (1, 1));
    assert_eq!(zero.local_ns(42), 42);
}
