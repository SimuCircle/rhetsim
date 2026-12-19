use rhetsim_plugin_abi::*;
use std::ffi::c_char;
use std::mem::{offset_of, size_of};

#[test]
fn abi_version_compatibility_rules() {
    assert!(abi_compatible(1, 0));
    assert!(!abi_compatible(2, 0));
    assert!(!abi_compatible(1, 1));
    assert!(!abi_compatible(0, 0));
}

#[test]
fn strings_and_error_buffers_are_bounded() {
    let view = RhStr::from_str("hello");
    assert_eq!(unsafe { view.to_str().unwrap() }, "hello");
    let mut buffer = [0u8; 4];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    error.set(RH_ERR_INVALID_CONFIG, "too long message");
    assert_eq!(error.code, RH_ERR_INVALID_CONFIG);
    assert_eq!(error.message_length, 4);
    assert_eq!(unsafe { error.message().unwrap() }, "too ");
    error.clear();
    assert_eq!(error.code, 0);
    assert!(unsafe { error.message() }.is_none());
}

#[test]
fn null_and_invalid_string_views_are_safe() {
    let invalid_bytes = [0xffu8];
    let invalid = RhStr {
        data: invalid_bytes.as_ptr() as *const c_char,
        len: invalid_bytes.len(),
    };
    assert!(unsafe { invalid.to_str() }.is_err());
    let null_nonempty = RhStr {
        data: std::ptr::null(),
        len: 4,
    };
    assert_eq!(unsafe { null_nonempty.to_str() }.unwrap(), "");
    assert!(null_nonempty.is_empty());
    assert_eq!(unsafe { RhStr::empty().to_string_lossy() }, "");
}

#[test]
fn error_messages_clamp_plugin_written_lengths() {
    let mut buffer = [0u8; 3];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    error.set(RH_ERR_INTERNAL, "abcdef");
    assert_eq!(error.message_length, 3);
    error.message_length = usize::MAX;
    assert_eq!(unsafe { error.message().unwrap() }, "abc");

    let mut empty = RhErrorV1::empty();
    empty.set(RH_ERR_INTERNAL, "ignored without buffer");
    assert_eq!(empty.code, RH_ERR_INTERNAL);
    assert_eq!(empty.message_length, 0);
    assert!(unsafe { empty.message() }.is_none());
}

#[test]
fn ffi_structs_have_expected_c_layout_shape() {
    assert_eq!(size_of::<RhStr>(), 2 * size_of::<usize>());
    assert_eq!(RH_CLASS_DESC_V1_BASE_SIZE, 112);
    assert_eq!(size_of::<RhClassDescV1>(), 128);
    assert_eq!(
        offset_of!(RhClassDescV1, profiles),
        RH_CLASS_DESC_V1_BASE_SIZE
    );
    assert_eq!(RH_CLASS_DESC_V1_PROFILES_END, size_of::<RhClassDescV1>());
    assert_eq!(offset_of!(RhErrorV1, code), 0);
    assert_eq!(offset_of!(RhHostApiV1, struct_size), 0);
    assert_eq!(offset_of!(RhHostUnitV1, userdata), 16);
    assert_eq!(offset_of!(RhPluginV1, class_count), 48);
    assert_eq!(offset_of!(RhPluginV1, classes), 56);
    assert_eq!(RH_PLUGIN_ENTRY_SYMBOL, "rh_plugin_entry_v1");
}
