use rhetsim_core::error::RhetError;

#[test]
fn lifecycle_error_variants_are_available_and_display() {
    let no_wake = RhetError::NoWakeSource("domain 'soc' has no usable wake channel".to_string());
    assert!(matches!(no_wake, RhetError::NoWakeSource(_)));
    assert!(no_wake.to_string().contains("no wake source"), "{no_wake}");

    let in_flight =
        RhetError::InFlight("reset while a boundary transaction is in flight".to_string());
    assert!(matches!(in_flight, RhetError::InFlight(_)));
    assert!(in_flight.to_string().contains("in flight"), "{in_flight}");
}
