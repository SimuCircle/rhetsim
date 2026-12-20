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
        // SAFETY: all SDK guards document that a non-null `err` points to a
        // live host-owned `RhErrorV1` buffer.
        unsafe {
            (*err).set(code, message);
        }
    }
}

fn error_from_buffer(err: &RhErrorV1, fallback: &str, code: i32) -> PluginError {
    // SAFETY: the host initializes the error buffer and its message pointer
    // before invoking the plugin callback.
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
            // SAFETY: `value_out` was checked non-null above and is documented
            // to point to host-owned writable storage.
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
    // SAFETY: the caller guarantees `unit` is a live pointer created by the
    // same plugin for `T`, and callback serialization prevents aliasing.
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
    // SAFETY: the caller supplies a valid `err` pointer and unit handle for
    // the duration of the callback.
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
    // SAFETY: the caller supplies a valid `err`/`value_out` pair and unit
    // handle for the duration of the callback.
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
// SAFETY: the host API table and callbacks remain valid and synchronized for
// the unit lifetime.
unsafe impl Send for HostUnit {}
// SAFETY: shared access only calls the host's synchronized callbacks.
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
        // SAFETY: the caller guarantees `api` points to a live host-owned
        // `RhHostUnitV1` for the unit lifetime.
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
        // SAFETY: `from_raw` validated `self.api` and the host keeps it alive
        // for the unit lifetime.
        unsafe { &*self.api }
    }

    /// Current deterministic clock in nanoseconds.
    pub fn now_ns(&self) -> u64 {
        let api = self.raw();
        // SAFETY: the host table supplies a valid callback and matching
        // userdata for the unit lifetime.
        unsafe { (api.now_ns)(api.userdata) }
    }

    /// Emit a trace event.
    pub fn trace(&self, category: &str, message: &str) {
        let api = self.raw();
        // SAFETY: the host table supplies a valid callback; the temporary
        // `RhStr` views live until the call returns.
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
        // SAFETY: the host callback writes at most `buf.len()` bytes into the
        // valid mutable slice, with `error` bounded to its local buffer.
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
        // SAFETY: `data` is a readable slice for the call and `error` is a
        // local writable buffer owned until the callback returns.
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
        // SAFETY: the host table callback and local error buffer satisfy the
        // ABI contract.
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
    // SAFETY: the caller guarantees `host` points to a live host API table
    // supplied to the exported entry function.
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
            // SAFETY: `host`/`err` are the ABI pointers supplied by the host
            // to the exported entry point; `plugin_entry` validates them.
            unsafe { $crate::plugin_entry(host, err, $entry) }
        }
    };
}
