use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_virtio_net::timing::*;

#[test]
fn functional_has_no_timing() {
    assert!(NetTiming::for_fidelity(FidelityLevel::Functional).is_none());
}

#[test]
fn serial_is_never_faster_than_overlapped() {
    let balanced = NetTiming::for_fidelity(FidelityLevel::Loose).unwrap();
    let accurate = NetTiming::for_fidelity(FidelityLevel::Approximate).unwrap();
    for (frames, bytes) in [(1, 64), (8, 8 * 1514), (64, 64 * 64)] {
        assert!(
            accurate.batch_ns(frames, bytes) >= balanced.batch_ns(frames, bytes),
            "frames={frames} bytes={bytes}"
        );
    }
}

#[test]
fn wire_time_matches_the_link_rate() {
    let timing = NetTiming::default_10g();
    assert_eq!(timing.wire_ns(10_000_000_000 / 8), 1_000_000_000);
    assert_eq!(timing.wire_ns(1250), 1000);
    assert_eq!(
        timing.batch_ns(0, 0),
        timing.notify_overhead_ns,
        "an empty batch still pays the kick"
    );
}
