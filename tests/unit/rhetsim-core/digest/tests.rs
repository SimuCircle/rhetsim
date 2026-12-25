use rhetsim_core::digest::*;

#[test]
fn matches_standard_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn prefix_is_stable() {
    assert_eq!(
        sha256_prefixed(b"abc"),
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn fnv1a64_matches_reference_values() {
    assert_eq!(rhetsim_core::digest::fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(rhetsim_core::digest::fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    let split = rhetsim_core::digest::fnv1a64_update(
        rhetsim_core::digest::fnv1a64_update(rhetsim_core::digest::FNV1A64_OFFSET_BASIS, b"hello "),
        b"world",
    );
    assert_eq!(split, rhetsim_core::digest::fnv1a64(b"hello world"));
}
