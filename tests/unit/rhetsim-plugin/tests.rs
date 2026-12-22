use rhetsim_plugin::*;
use std::ffi::c_void;

#[test]
fn guards_convert_panics_and_errors() {
    let mut buffer = [0u8; 256];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    let status = unsafe { guard_status(&mut error, || Err(PluginError::invalid_config("bad"))) };
    assert_eq!(status, RH_ERR_INVALID_CONFIG);
    assert_eq!(error.code, RH_ERR_INVALID_CONFIG);
    assert_eq!(unsafe { error.message().unwrap() }, "bad");

    let status = unsafe { guard_status(&mut error, || panic!("boom")) };
    assert_eq!(status, RH_ERR_PANIC);
    assert_eq!(error.code, RH_ERR_PANIC);
    assert_eq!(unsafe { error.message().unwrap() }, "boom");
}

unsafe extern "C" fn test_log(_level: u32, _message: RhStr) {}

#[test]
fn guards_handle_null_error_and_output_pointers() {
    let status = unsafe {
        guard_status(std::ptr::null_mut(), || {
            Err(PluginError::new(RH_ERR_INTERNAL, "no buffer"))
        })
    };
    assert_eq!(status, RH_ERR_INTERNAL);

    let mut buffer = [0u8; 64];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    let status = unsafe { guard_value(&mut error, std::ptr::null_mut(), || Ok(7)) };
    assert_eq!(status, RH_ERR_INVALID_ARG);
    assert_eq!(
        unsafe { error.message().unwrap() },
        "null MMIO value output"
    );

    let created = unsafe { guard_create(&mut error, || panic!("create panic")) };
    assert!(created.is_null());
    assert_eq!(error.code, RH_ERR_PANIC);
    assert!(unsafe { error.message().unwrap() }.contains("create panic"));

    let err = unsafe { unit_mut::<u8>(std::ptr::null_mut()) }.expect_err("null unit");
    assert_eq!(err.code, RH_ERR_INVALID_ARG);
}

unsafe extern "C" fn noop_now(_userdata: *mut c_void) -> u64 {
    0
}
unsafe extern "C" fn noop_trace(_userdata: *mut c_void, _category: RhStr, _message: RhStr) {}
unsafe extern "C" fn noop_dma_read(
    _userdata: *mut c_void,
    _addr: u64,
    _buf: *mut u8,
    _len: usize,
    _err: *mut RhErrorV1,
) -> i32 {
    RH_OK
}
unsafe extern "C" fn noop_dma_write(
    _userdata: *mut c_void,
    _addr: u64,
    _data: *const u8,
    _len: usize,
    _err: *mut RhErrorV1,
) -> i32 {
    RH_OK
}
unsafe extern "C" fn noop_irq(
    _userdata: *mut c_void,
    _line: u32,
    _level: u32,
    _err: *mut RhErrorV1,
) -> i32 {
    RH_OK
}

fn test_host_unit(userdata: *mut c_void) -> RhHostUnitV1 {
    RhHostUnitV1 {
        struct_size: std::mem::size_of::<RhHostUnitV1>() as u32,
        abi_major: RH_PLUGIN_ABI_MAJOR,
        abi_minor: RH_PLUGIN_ABI_MINOR,
        userdata,
        now_ns: noop_now,
        trace_emit: noop_trace,
        dma_read: noop_dma_read,
        dma_write: noop_dma_write,
        irq_set: noop_irq,
    }
}

#[test]
fn host_unit_rejects_invalid_abi_pointers_before_deref() {
    let mut marker = 0u8;
    let valid = test_host_unit((&mut marker as *mut u8) as *mut c_void);
    assert!(unsafe { HostUnit::from_raw(std::ptr::null()) }.is_err());

    let mut small = valid;
    small.struct_size = 0;
    let error = unsafe { HostUnit::from_raw(&small) }.expect_err("small struct");
    assert_eq!(error.code, RH_ERR_VERSION);

    let mut bad_abi = valid;
    bad_abi.abi_major = RH_PLUGIN_ABI_MAJOR + 1;
    let error = unsafe { HostUnit::from_raw(&bad_abi) }.expect_err("bad ABI");
    assert_eq!(error.code, RH_ERR_VERSION);

    let mut null_userdata = valid;
    null_userdata.userdata = std::ptr::null_mut();
    let error = unsafe { HostUnit::from_raw(&null_userdata) }.expect_err("null userdata");
    assert_eq!(error.code, RH_ERR_INVALID_ARG);

    let host = unsafe { HostUnit::from_raw(&valid) }.expect("valid host");
    assert_eq!(host.now_ns(), 0);
    host.trace("test", "message");
    assert!(host.dma_read(0, &mut []).is_ok());
}

unsafe extern "C" fn failing_dma_read(
    _userdata: *mut c_void,
    _addr: u64,
    _buf: *mut u8,
    _len: usize,
    err: *mut RhErrorV1,
) -> i32 {
    assert!(err.is_null());
    RH_ERR_ADDRESS
}

unsafe extern "C" fn failing_irq(
    _userdata: *mut c_void,
    _line: u32,
    _level: u32,
    err: *mut RhErrorV1,
) -> i32 {
    assert!(err.is_null());
    RH_ERR_IRQ
}

#[test]
fn host_unit_builds_errors_from_status_codes() {
    let mut marker = 0u8;
    let mut api = test_host_unit((&mut marker as *mut u8) as *mut c_void);
    api.dma_read = failing_dma_read;
    api.irq_set = failing_irq;
    let host = unsafe { HostUnit::from_raw(&api) }.expect("valid host");
    let mut buf = [0u8; 4];
    let dma = host.dma_read(0, &mut buf).expect_err("DMA failure");
    assert_eq!(dma.code, RH_ERR_ADDRESS);
    assert_eq!(dma.message, "DMA read failed");
    let irq = host.irq_set(0, true).expect_err("IRQ failure");
    assert_eq!(irq.code, RH_ERR_IRQ);
    assert_eq!(irq.message, "IRQ set failed");
}

#[test]
fn entry_rejects_incompatible_host_abi() {
    let host = RhHostApiV1 {
        struct_size: std::mem::size_of::<RhHostApiV1>() as u32,
        abi_major: 2,
        abi_minor: 0,
        log: test_log,
    };
    let mut buffer = [0u8; 128];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    let plugin = unsafe { plugin_entry(&host, &mut error, |_| Ok(std::ptr::null())) };
    assert!(plugin.is_null());
    assert_eq!(error.code, RH_ERR_VERSION);
}
