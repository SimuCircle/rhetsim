//! Rust author SDK for RhetSim dynamic component plugins (ABI v1).
//!
//! The ABI itself is plain C ([`rhetsim_plugin_abi`]). This crate wraps the
//! repetitive boundary code for Rust authors:
//!
//! - panic-safe FFI guards (`catch_unwind` → [`RH_ERR_PANIC`]);
//! - a safe [`HostUnit`] wrapper around the host callback table;
//! - helpers for error buffers and unit handle downcasting.
//!
//! Plugins export [`ABI`] entry points as `extern "C"` functions wrapped by
//! [`guard_create`], [`guard_status`], [`guard_value`] and friends, then
//! return a static [`RhPluginV1`] table from the entry function. The
//! `export_plugin_entry!` macro emits the required `rh_plugin_entry_v1`
//! symbol with host ABI validation and panic isolation.

pub use rhetsim_plugin_abi as abi;
pub use rhetsim_plugin_abi::*;

use std::any::Any;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Error returned by Rust SDK helpers/plugin callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    /// ABI status code ([`RH_ERR_*`]).
    pub code: i32,
    /// Human-readable message.
    pub message: String,
}

impl PluginError {
    /// Create an error with an explicit code.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Invalid argument error.
    pub fn invalid_arg(message: impl Into<String>) -> Self {
        Self::new(RH_ERR_INVALID_ARG, message)
    }

    /// Invalid configuration error.
    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::new(RH_ERR_INVALID_CONFIG, message)
    }

    /// Unsupported operation error.
    pub fn not_supported(message: impl Into<String>) -> Self {
        Self::new(RH_ERR_NOT_SUPPORTED, message)
    }

    /// Address/access failure.
    pub fn address(message: impl Into<String>) -> Self {
        Self::new(RH_ERR_ADDRESS, message)
    }

    /// DMA failure.
    pub fn dma(message: impl Into<String>) -> Self {
        Self::new(RH_ERR_DMA, message)
    }

    /// Panic caught at the ABI boundary.
    pub fn panic(message: impl Into<String>) -> Self {
        Self::new(RH_ERR_PANIC, message)
    }
}

/// SDK result alias.
pub type PluginResult<T> = Result<T, PluginError>;

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic in plugin callback".to_string()
    }
}

fn write_error(err: *mut RhErrorV1, code: i32, message: &str) {
    if !err.is_null() {
        unsafe {
            (*err).set(code, message);
        }
    }
}

fn error_from_buffer(err: &RhErrorV1, fallback: &str, code: i32) -> PluginError {
    let message = unsafe { err.message() }
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| fallback.to_string());
    PluginError::new(code, message)
}

/// Run a plugin status callback with panic isolation.
///
/// # Safety
///
/// `err` must be null or point to a valid host-owned [`RhErrorV1`].
pub unsafe fn guard_status(err: *mut RhErrorV1, f: impl FnOnce() -> PluginResult<()>) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => RH_OK,
        Ok(Err(error)) => {
            write_error(err, error.code, &error.message);
            error.code
        }
        Err(payload) => {
            let message = panic_message(payload);
            write_error(err, RH_ERR_PANIC, &message);
            RH_ERR_PANIC
        }
    }
}

/// Run a plugin create callback with panic isolation.
///
/// # Safety
///
/// `err` must be null or point to a valid host-owned [`RhErrorV1`].
pub unsafe fn guard_create(
    err: *mut RhErrorV1,
    f: impl FnOnce() -> PluginResult<*mut c_void>,
) -> *mut c_void {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(pointer)) => pointer,
        Ok(Err(error)) => {
            write_error(err, error.code, &error.message);
            std::ptr::null_mut()
        }
        Err(payload) => {
            let message = panic_message(payload);
            write_error(err, RH_ERR_PANIC, &message);
            std::ptr::null_mut()
        }
    }
}

/// Run a plugin MMIO read callback that writes `value_out`.
///
/// # Safety
///
/// `err` and `value_out` must be null or valid host-owned pointers.
pub unsafe fn guard_value(
    err: *mut RhErrorV1,
    value_out: *mut u64,
    f: impl FnOnce() -> PluginResult<u64>,
) -> i32 {
    if value_out.is_null() {
        write_error(err, RH_ERR_INVALID_ARG, "null MMIO value output");
        return RH_ERR_INVALID_ARG;
    }
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => {
            unsafe {
                *value_out = value;
            }
            RH_OK
        }
        Ok(Err(error)) => {
            write_error(err, error.code, &error.message);
            error.code
        }
        Err(payload) => {
            let message = panic_message(payload);
            write_error(err, RH_ERR_PANIC, &message);
            RH_ERR_PANIC
        }
    }
}

/// Run a plugin destroy callback with panic isolation.
///
/// Destroy has no error buffer in ABI v1; a panic is swallowed after being
/// logged by the host/unwinding hook.
pub fn guard_destroy(f: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(f));
}

/// Downcast an opaque unit handle to `&mut T`.
///
/// # Safety
///
/// `unit` must be null or a live pointer returned by the same plugin's
/// `create` callback for type `T`.
pub unsafe fn unit_mut<'a, T>(unit: *mut c_void) -> PluginResult<&'a mut T> {
    if unit.is_null() {
        return Err(PluginError::invalid_arg("null unit handle"));
    }
    Ok(unsafe { &mut *(unit as *mut T) })
}

/// Guard a unit callback requiring a status result.
///
/// # Safety
///
/// `unit` must be null or a live handle; `err` must be null or a valid error
/// buffer.
pub unsafe fn guard_unit_status<T>(
    unit: *mut c_void,
    err: *mut RhErrorV1,
    f: impl FnOnce(&mut T) -> PluginResult<()>,
) -> i32 {
    unsafe {
        guard_status(err, || {
            let state = unit_mut::<T>(unit)?;
            f(state)
        })
    }
}

/// Guard a unit callback that returns an MMIO value.
///
/// # Safety
///
/// Same as [`guard_unit_status`]; `value_out` must be null or writable.
pub unsafe fn guard_unit_value<T>(
    unit: *mut c_void,
    err: *mut RhErrorV1,
    value_out: *mut u64,
    f: impl FnOnce(&mut T) -> PluginResult<u64>,
) -> i32 {
    unsafe {
        guard_value(err, value_out, || {
            let state = unit_mut::<T>(unit)?;
            f(state)
        })
    }
}

/// Safe wrapper around the per-unit host callback table.
#[derive(Clone, Copy, Debug)]
pub struct HostUnit {
    api: *const RhHostUnitV1,
}

// Host callbacks are host-owned and thread-safe for the unit lifetime
// (CK-TS1); plugin code may call them from any thread allowed by its
// concurrency declaration.
unsafe impl Send for HostUnit {}
unsafe impl Sync for HostUnit {}

impl HostUnit {
    /// Validate and wrap a host unit callback table.
    ///
    /// # Safety
    ///
    /// `api` must point to a valid [`RhHostUnitV1`] for the lifetime of the
    /// unit (host guarantees it until `destroy`).
    pub unsafe fn from_raw(api: *const RhHostUnitV1) -> PluginResult<Self> {
        if api.is_null() {
            return Err(PluginError::invalid_arg("null host unit API"));
        }
        let api_ref = unsafe { &*api };
        if (api_ref.struct_size as usize) < std::mem::size_of::<RhHostUnitV1>() {
            return Err(PluginError::new(
                RH_ERR_VERSION,
                "host unit API structure is too small",
            ));
        }
        if !abi_compatible(api_ref.abi_major, api_ref.abi_minor) {
            return Err(PluginError::new(
                RH_ERR_VERSION,
                format!(
                    "host unit API ABI {}.{} does not match plugin ABI {}.{}",
                    api_ref.abi_major, api_ref.abi_minor, RH_PLUGIN_ABI_MAJOR, RH_PLUGIN_ABI_MINOR
                ),
            ));
        }
        if api_ref.userdata.is_null() {
            return Err(PluginError::invalid_arg("null host unit userdata"));
        }
        Ok(Self { api })
    }

    fn raw(&self) -> &RhHostUnitV1 {
        unsafe { &*self.api }
    }

    /// Current deterministic clock in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        let api = self.raw();
        unsafe { (api.now_ns)(api.userdata) }
    }

    /// Emit a trace event.
    pub fn trace(&self, category: &str, message: &str) {
        let api = self.raw();
        unsafe {
            (api.trace_emit)(
                api.userdata,
                RhStr::from_str(category),
                RhStr::from_str(message),
            );
        }
    }

    /// Read guest memory through the unit's DMA bus.
    pub fn dma_read(&self, addr: u64, buf: &mut [u8]) -> PluginResult<()> {
        let api = self.raw();
        let mut bytes = [0u8; 512];
        let mut error = RhErrorV1::with_buffer(&mut bytes);
        let status =
            unsafe { (api.dma_read)(api.userdata, addr, buf.as_mut_ptr(), buf.len(), &mut error) };
        let code = if error.code != 0 { error.code } else { status };
        if code == RH_OK {
            Ok(())
        } else {
            Err(error_from_buffer(&error, "DMA read failed", code))
        }
    }

    /// Write guest memory through the unit's DMA bus.
    pub fn dma_write(&self, addr: u64, data: &[u8]) -> PluginResult<()> {
        let api = self.raw();
        let mut bytes = [0u8; 512];
        let mut error = RhErrorV1::with_buffer(&mut bytes);
        let status =
            unsafe { (api.dma_write)(api.userdata, addr, data.as_ptr(), data.len(), &mut error) };
        let code = if error.code != 0 { error.code } else { status };
        if code == RH_OK {
            Ok(())
        } else {
            Err(error_from_buffer(&error, "DMA write failed", code))
        }
    }

    /// Drive one of the unit's IRQ source lines.
    pub fn irq_set(&self, line: u32, level: bool) -> PluginResult<()> {
        let api = self.raw();
        let mut bytes = [0u8; 512];
        let mut error = RhErrorV1::with_buffer(&mut bytes);
        let status = unsafe { (api.irq_set)(api.userdata, line, u32::from(level), &mut error) };
        let code = if error.code != 0 { error.code } else { status };
        if code == RH_OK {
            Ok(())
        } else {
            Err(error_from_buffer(&error, "IRQ set failed", code))
        }
    }
}

/// Entry wrapper with host ABI validation and panic isolation.
///
/// Plugins normally use [`export_plugin_entry!`] instead of calling this
/// directly.
///
/// # Safety
///
/// `host` and `err` must be null or valid ABI pointers supplied by the host
/// to the exported dynamic plugin entry point.
pub unsafe fn plugin_entry(
    host: *const RhHostApiV1,
    err: *mut RhErrorV1,
    entry: fn(&RhHostApiV1) -> PluginResult<*const RhPluginV1>,
) -> *const RhPluginV1 {
    if host.is_null() {
        write_error(err, RH_ERR_VERSION, "null host API");
        return std::ptr::null();
    }
    let host_ref = unsafe { &*host };
    if (host_ref.struct_size as usize) < std::mem::size_of::<RhHostApiV1>() {
        write_error(err, RH_ERR_VERSION, "host API structure is too small");
        return std::ptr::null();
    }
    if !abi_compatible(host_ref.abi_major, host_ref.abi_minor) {
        write_error(
            err,
            RH_ERR_VERSION,
            &format!(
                "host ABI {}.{} does not match plugin ABI {}.{}",
                host_ref.abi_major, host_ref.abi_minor, RH_PLUGIN_ABI_MAJOR, RH_PLUGIN_ABI_MINOR
            ),
        );
        return std::ptr::null();
    }
    match catch_unwind(AssertUnwindSafe(|| entry(host_ref))) {
        Ok(Ok(plugin)) => plugin,
        Ok(Err(error)) => {
            write_error(err, error.code, &error.message);
            std::ptr::null()
        }
        Err(payload) => {
            let message = panic_message(payload);
            write_error(err, RH_ERR_PANIC, &message);
            std::ptr::null()
        }
    }
}

/// Export the required `rh_plugin_entry_v1` symbol.
///
/// The supplied function must have the signature
/// `fn(&RhHostApiV1) -> PluginResult<*const RhPluginV1>`.
#[macro_export]
macro_rules! export_plugin_entry {
    ($entry:path) => {
        #[no_mangle]
        pub unsafe extern "C" fn rh_plugin_entry_v1(
            host: *const $crate::RhHostApiV1,
            err: *mut $crate::RhErrorV1,
        ) -> *const $crate::RhPluginV1 {
            unsafe { $crate::plugin_entry(host, err, $entry) }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_convert_panics_and_errors() {
        let mut buffer = [0u8; 256];
        let mut error = RhErrorV1::with_buffer(&mut buffer);
        let status =
            unsafe { guard_status(&mut error, || Err(PluginError::invalid_config("bad"))) };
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
}
