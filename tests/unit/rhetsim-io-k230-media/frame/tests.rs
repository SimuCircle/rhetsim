use rhetsim_io_k230_media::frame::*;

#[test]
fn pattern_is_deterministic_and_frame_dependent() {
    let first = pattern(1, 0, 0, 16);
    assert_eq!(first, pattern(1, 0, 0, 16));
    assert_ne!(first, pattern(1, 1, 0, 16));
}

#[test]
fn fnv_matches_the_reference_value() {
    assert_eq!(fnv1a_update(0x811c_9dc5, b""), 0x811c_9dc5);
    assert_eq!(fnv1a_update(0x811c_9dc5, b"a"), 0xe40c_292c);
}
