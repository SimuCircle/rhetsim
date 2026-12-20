use rhetsim_kit::boundary::*;

#[test]
fn channel_capabilities_cover_the_runtime_surface() {
    let caps = BoundaryKind::Channel.capabilities();
    assert!(caps.contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(caps.contains(BoundaryCapabilities::IRQ_ROUTE));
    assert!(caps.contains(BoundaryCapabilities::SHARED_STATE));
    assert!(caps.contains(BoundaryCapabilities::SYNC));
    assert!(caps.contains(BoundaryCapabilities::POWER_CONTROL));
    assert!(!caps.contains(BoundaryCapabilities::DMA_PORT));
    assert_eq!(
        caps.names(),
        vec![
            "address_window",
            "irq_route",
            "shared_state",
            "sync",
            "power_control"
        ]
    );
    assert_eq!(BoundaryKind::Channel.name(), "channel");
}

#[test]
fn side_ids_have_stable_indices_and_peers() {
    assert_eq!(BoundarySideId::A.index(), 0);
    assert_eq!(BoundarySideId::B.index(), 1);
    assert_eq!(BoundarySideId::A.peer(), BoundarySideId::B);
    assert_eq!(BoundarySideId::B.peer(), BoundarySideId::A);
    assert_eq!(BoundarySideId::A.name(), "a");
    assert_eq!(BoundarySideId::B.name(), "b");
}

#[test]
fn boundary_id_and_state_names_are_stable() {
    let id = BoundaryId::new("mbox0");
    assert_eq!(id.as_str(), "mbox0");
    assert_eq!(id.to_string(), "mbox0");
    assert_eq!(BoundaryState::Created.name(), "created");
    assert_eq!(BoundaryState::Armed.name(), "armed");
    assert_eq!(BoundaryState::Quiesced.name(), "quiesced");
}
