//! Stable C ABI v1 for RhetSim component plugins.
//!
//! This crate is the single source of truth for the plugin boundary types.
//! The matching C header is `include/rhetsim_plugin.h`. All structs are
//! `#[repr(C)]`, carry a `struct_size` field (except the fixed string/error
//! helper structs) and are append-only within ABI major version 1.
//!
//! The ABI is deliberately small: a device plugin exports
//! [`RhPluginEntryV1`] under the symbol `rh_plugin_entry_v1`, returns a table
//! of class descriptors, and implements a unit vtable with MMIO, reset and
//! host callback access (DMA, IRQ, clock, trace, log). CPU/executable,
//! boundary, composite and PCIe classes are not part of ABI v1.

use std::ffi::{c_char, c_void};

/// ABI major version implemented by this crate.
pub const RH_PLUGIN_ABI_MAJOR: u32 = 1;
/// ABI minor version implemented by this crate.
pub const RH_PLUGIN_ABI_MINOR: u32 = 0;

/// Symbol exported by a dynamic plugin library.
pub const RH_PLUGIN_ENTRY_SYMBOL: &str = "rh_plugin_entry_v1";

/// Maximum byte length accepted for a host/plugin text view (`RhStr`).
pub const RH_MAX_TEXT_BYTES: usize = 1 << 20;
/// Maximum byte length accepted for one host DMA callback transfer.
pub const RH_MAX_DMA_BYTES: usize = 64 << 20;
/// Maximum message-buffer capacity accepted when writing an error out-buffer.
pub const RH_MAX_ERROR_BYTES: usize = 4096;
/// Maximum class descriptor stride accepted by the host loader.
pub const RH_MAX_CLASS_DESC_BYTES: usize = 64 << 10;

/// Success status code.
pub const RH_OK: i32 = 0;
/// Invalid argument or null handle.
pub const RH_ERR_INVALID_ARG: i32 = 1;
/// Configuration rejected by the plugin validator or host.
pub const RH_ERR_INVALID_CONFIG: i32 = 2;
/// Operation is not supported by this unit.
pub const RH_ERR_NOT_SUPPORTED: i32 = 3;
/// A panic was caught at the ABI boundary.
pub const RH_ERR_PANIC: i32 = 4;
/// Internal plugin failure.
pub const RH_ERR_INTERNAL: i32 = 5;
/// Address mapping/access failure.
pub const RH_ERR_ADDRESS: i32 = 6;
/// IRQ line failure.
pub const RH_ERR_IRQ: i32 = 7;
/// DMA bus failure.
pub const RH_ERR_DMA: i32 = 8;
/// Clock failure.
pub const RH_ERR_CLOCK: i32 = 9;
/// ABI or component version mismatch.
pub const RH_ERR_VERSION: i32 = 10;
/// Resource is busy (for example an instance count prevents unload).
pub const RH_ERR_BUSY: i32 = 11;
/// Operation is invalid in the current state.
pub const RH_ERR_INVALID_STATE: i32 = 12;

/// Log severity for [`RhHostApiV1::log`].
pub const RH_LOG_ERROR: u32 = 0;
/// Log severity for [`RhHostApiV1::log`].
pub const RH_LOG_WARN: u32 = 1;
/// Log severity for [`RhHostApiV1::log`].
pub const RH_LOG_INFO: u32 = 2;
/// Log severity for [`RhHostApiV1::log`].
pub const RH_LOG_DEBUG: u32 = 3;
/// Log severity for [`RhHostApiV1::log`].
pub const RH_LOG_TRACE: u32 = 4;

/// Component category values for [`RhClassDescV1::category`].
pub const RH_CATEGORY_CPU: u32 = 0;
/// Accelerator category.
pub const RH_CATEGORY_ACCELERATOR: u32 = 1;
/// Memory category.
pub const RH_CATEGORY_MEMORY: u32 = 2;
/// Interrupt controller category.
pub const RH_CATEGORY_INTERRUPT_CONTROLLER: u32 = 3;
/// I/O category.
pub const RH_CATEGORY_IO: u32 = 4;
/// Bus category (not supported by ABI v1).
pub const RH_CATEGORY_BUS: u32 = 5;
/// Cache category.
pub const RH_CATEGORY_CACHE: u32 = 6;
/// Storage category.
pub const RH_CATEGORY_STORAGE: u32 = 7;
/// Network category.
pub const RH_CATEGORY_NET: u32 = 8;
/// Character device category.
pub const RH_CATEGORY_CHAR: u32 = 9;
/// Miscellaneous category.
pub const RH_CATEGORY_MISC: u32 = 10;

/// Component role bit: addressable MMIO device.
pub const RH_ROLE_MMIO_DEVICE: u32 = 1 << 0;
/// Component role bit: IRQ source.
pub const RH_ROLE_IRQ_SOURCE: u32 = 1 << 1;
/// Component role bit: IRQ sink (not supported by ABI v1).
pub const RH_ROLE_IRQ_SINK: u32 = 1 << 2;
/// Component role bit: DMA initiator.
pub const RH_ROLE_DMA_INITIATOR: u32 = 1 << 3;
/// Component role bit: executable (not supported by ABI v1).
pub const RH_ROLE_EXECUTABLE: u32 = 1 << 4;
/// Component role bit: memory.
pub const RH_ROLE_MEMORY: u32 = 1 << 5;
/// Component role bit: composite (not supported by ABI v1).
pub const RH_ROLE_COMPOSITE: u32 = 1 << 6;
/// Component role bit: timing model.
pub const RH_ROLE_TIMING_MODEL: u32 = 1 << 7;
/// Component role bit: interrupt provider (PLIC-style).
pub const RH_ROLE_IRQ_PROVIDER: u32 = 1 << 8;
/// Component role bit: timer source (CLINT-style).
pub const RH_ROLE_TIMER_SOURCE: u32 = 1 << 9;
/// Component role bit: boot-protocol unit.
pub const RH_ROLE_BOOT_PROTOCOL: u32 = 1 << 10;
/// Component role bit: system describer (DTB/ACPI).
pub const RH_ROLE_SYSTEM_DESCRIBER: u32 = 1 << 11;
/// Component role bit: domain main memory.
pub const RH_ROLE_MAIN_MEMORY: u32 = 1 << 12;
/// Component role bit: console.
pub const RH_ROLE_CONSOLE: u32 = 1 << 13;
/// Component role bit: shutdown sink (test-device style).
pub const RH_ROLE_SHUTDOWN_SINK: u32 = 1 << 14;
/// Component role bit: debuggable.
pub const RH_ROLE_DEBUGGABLE: u32 = 1 << 15;

/// Roles accepted by ABI v1.
pub const RH_ROLES_SUPPORTED_V1: u32 = RH_ROLE_MMIO_DEVICE
    | RH_ROLE_IRQ_SOURCE
    | RH_ROLE_DMA_INITIATOR
    | RH_ROLE_MEMORY
    | RH_ROLE_IRQ_PROVIDER
    | RH_ROLE_TIMER_SOURCE
    | RH_ROLE_BOOT_PROTOCOL
    | RH_ROLE_SYSTEM_DESCRIBER
    | RH_ROLE_MAIN_MEMORY
    | RH_ROLE_CONSOLE
    | RH_ROLE_SHUTDOWN_SINK
    | RH_ROLE_DEBUGGABLE;

/// Runtime capability bit values (matching `rhetsim_core::unit::UnitCaps`).
pub const RH_CAP_EXECUTABLE: u32 = 1 << 0;
/// Addressable MemTarget capability.
pub const RH_CAP_ADDRESSABLE: u32 = 1 << 1;
/// IRQ source capability.
pub const RH_CAP_IRQ_SOURCE: u32 = 1 << 2;
/// IRQ sink capability (not supported by ABI v1).
pub const RH_CAP_IRQ_SINK: u32 = 1 << 3;
/// Composite capability (not supported by ABI v1).
pub const RH_CAP_COMPOSITE: u32 = 1 << 4;
/// Debuggable capability (not supported by ABI v1).
pub const RH_CAP_DEBUGGABLE: u32 = 1 << 5;
/// Snapshot capability (not supported by ABI v1).
pub const RH_CAP_SNAPSHOTTABLE: u32 = 1 << 6;
/// Transaction engine capability (not supported by ABI v1).
pub const RH_CAP_TRANSACTIONAL: u32 = 1 << 7;
/// Timing model capability (not supported by ABI v1).
pub const RH_CAP_TIMED: u32 = 1 << 8;

/// Caps accepted by ABI v1.
pub const RH_CAPS_SUPPORTED_V1: u32 = RH_CAP_ADDRESSABLE | RH_CAP_IRQ_SOURCE;

/// Fidelity bit: functional (L0).
pub const RH_FIDELITY_FUNCTIONAL: u32 = 1 << 0;
/// Fidelity bit: analytical (L1).
pub const RH_FIDELITY_ANALYTICAL: u32 = 1 << 1;
/// Fidelity bit: loose (L2).
pub const RH_FIDELITY_LOOSE: u32 = 1 << 2;
/// Fidelity bit: approximate (L3).
pub const RH_FIDELITY_APPROXIMATE: u32 = 1 << 3;
/// Fidelity bit: cycle accurate (L4).
pub const RH_FIDELITY_CYCLE_ACCURATE: u32 = 1 << 4;

/// Concurrency declaration: all entry points are internally synchronized.
pub const RH_CONCURRENCY_THREAD_SAFE: u32 = 1;
/// Concurrency declaration: host serializes calls to this unit.
pub const RH_CONCURRENCY_HOST_LOCKED: u32 = 2;
/// Concurrency declaration: single-threaded only (rejected by ABI v1 host).
pub const RH_CONCURRENCY_SINGLE_THREAD: u32 = 3;

/// Parsed SemVer 2.0.0 core version (`major.minor.patch`).
///
/// Pre-release and build metadata are validated but not stored; use the full
/// string when an identity/pin needs them. Component and plugin versions are
/// SemVer metadata and do **not** participate in ABI compatibility checks
/// ([`abi_compatible`] compares the ABI major/minor fields only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    /// Major version.
    pub major: u64,
    /// Minor version.
    pub minor: u64,
    /// Patch version.
    pub patch: u64,
}

impl SemVer {
    /// Parse a strict SemVer 2.0.0 string.
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        if value.is_empty() {
            return Err("empty version");
        }
        let (without_build, build) = match value.split_once('+') {
            Some((left, build)) => (left, Some(build)),
            None => (value, None),
        };
        if let Some(build) = build {
            validate_identifiers(build, true).map_err(|_| "invalid build metadata")?;
        }
        let (core, prerelease) = match without_build.split_once('-') {
            Some((core, prerelease)) => (core, Some(prerelease)),
            None => (without_build, None),
        };
        if let Some(prerelease) = prerelease {
            validate_identifiers(prerelease, false).map_err(|_| "invalid pre-release")?;
        }
        let mut parts = core.split('.');
        let Some(major) = parts.next() else {
            return Err("expected major.minor.patch");
        };
        let Some(minor) = parts.next() else {
            return Err("expected major.minor.patch");
        };
        let Some(patch) = parts.next() else {
            return Err("expected major.minor.patch");
        };
        if parts.next().is_some() {
            return Err("expected major.minor.patch");
        }
        Ok(Self {
            major: parse_numeric(major)?,
            minor: parse_numeric(minor)?,
            patch: parse_numeric(patch)?,
        })
    }
}

fn parse_numeric(part: &str) -> Result<u64, &'static str> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid numeric component");
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err("leading zero in numeric component");
    }
    part.parse::<u64>()
        .map_err(|_| "numeric component overflow")
}

fn validate_identifiers(value: &str, allow_leading_zero: bool) -> Result<(), ()> {
    if value.is_empty() {
        return Err(());
    }
    for identifier in value.split('.') {
        if identifier.is_empty()
            || !identifier
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(());
        }
        if !allow_leading_zero
            && identifier.bytes().all(|byte| byte.is_ascii_digit())
            && identifier.len() > 1
            && identifier.starts_with('0')
        {
            return Err(());
        }
    }
    Ok(())
}

/// Parse a strict SemVer 2.0.0 string.
pub fn parse_semver(value: &str) -> Result<SemVer, &'static str> {
    SemVer::parse(value)
}

/// A borrowed UTF-8 string view `(ptr, len)`.
///
/// The bytes are not required to be NUL terminated. A null pointer with
/// length zero represents an empty string. The owner keeps the bytes alive
/// for the duration documented by the owning structure/call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhStr {
    /// Pointer to UTF-8 bytes.
    pub data: *const c_char,
    /// Byte length.
    pub len: usize,
}

// SAFETY: string views in static plugin metadata are immutable for the
// plugin lifetime; the host copies them during load/calls.
unsafe impl Send for RhStr {}
// SAFETY: shared access only reads immutable bytes during the documented
// borrow lifetime.
unsafe impl Sync for RhStr {}

impl RhStr {
    /// Empty string view.
    pub const fn empty() -> Self {
        Self {
            data: std::ptr::null(),
            len: 0,
        }
    }

    /// View from a static Rust string.
    pub const fn from_str(value: &str) -> Self {
        Self {
            data: value.as_ptr() as *const c_char,
            len: value.len(),
        }
    }

    /// Whether the view is empty.
    pub fn is_empty(self) -> bool {
        self.len == 0 || self.data.is_null()
    }

    /// Decode as UTF-8, returning an owned copy.
    ///
    /// The returned `String` owns its data, so no reference escapes the
    /// call: a plugin-owned buffer can never outlive its owner through this
    /// API. Use [`RhStr::to_string_lossy`] to tolerate invalid UTF-8.
    ///
    /// # Safety
    ///
    /// `data` must point to `len` readable bytes valid for the duration of
    /// the call. The ABI trust boundary must validate plugin-provided
    /// pointers before construction.
    pub unsafe fn to_str(self) -> Result<String, std::str::Utf8Error> {
        if self.len == 0 || self.data.is_null() {
            return Ok(String::new());
        }
        // SAFETY: the caller guarantees `data` is valid for `len` readable
        // bytes for the duration of this call.
        let bytes = std::slice::from_raw_parts(self.data as *const u8, self.len);
        std::str::from_utf8(bytes).map(str::to_owned)
    }

    /// Copy into an owned string (lossy on invalid UTF-8).
    ///
    /// # Safety
    ///
    /// Same validity requirements as [`RhStr::to_str`].
    pub unsafe fn to_string_lossy(self) -> String {
        if self.len == 0 || self.data.is_null() {
            return String::new();
        }
        // SAFETY: the caller guarantees `data` is valid for `len` readable
        // bytes for the duration of this call.
        let bytes = std::slice::from_raw_parts(self.data as *const u8, self.len);
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Error/status message buffer passed by the host to plugin calls.
///
/// The host owns the message buffer (`message..message + message_capacity`).
/// The plugin writes at most `message_capacity` bytes and records the used
/// length in `message_length`. The plugin must not allocate or free it.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhErrorV1 {
    /// Numeric status code (0 = success).
    pub code: i32,
    /// Host-owned message bytes buffer.
    pub message: *mut c_char,
    /// Buffer capacity in bytes.
    pub message_capacity: usize,
    /// Written message length in bytes.
    pub message_length: usize,
}

impl RhErrorV1 {
    /// Empty error with no buffer.
    pub const fn empty() -> Self {
        Self {
            code: 0,
            message: std::ptr::null_mut(),
            message_capacity: 0,
            message_length: 0,
        }
    }

    /// Error value bound to a host buffer.
    pub fn with_buffer(buffer: &mut [u8]) -> Self {
        Self {
            code: 0,
            message: buffer.as_mut_ptr() as *mut c_char,
            message_capacity: buffer.len(),
            message_length: 0,
        }
    }

    /// Clear code and message length.
    pub fn clear(&mut self) {
        self.code = 0;
        self.message_length = 0;
    }

    /// Set the status code and copy a message into the host buffer.
    pub fn set(&mut self, code: i32, message: &str) {
        self.code = code;
        self.message_length = 0;
        if self.message.is_null() || self.message_capacity == 0 {
            return;
        }
        let bytes = message.as_bytes();
        let copy = bytes.len().min(self.message_capacity);
        // SAFETY: `message` is non-null and points to `message_capacity`
        // writable bytes per the host buffer contract; `copy` is bounded by
        // the capacity and the source is a valid Rust slice.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.message as *mut u8, copy);
        }
        self.message_length = copy;
    }

    /// Read the bounded message as a lossy string.
    ///
    /// # Safety
    ///
    /// If `message` is non-null it must point to `message_capacity` readable
    /// bytes owned by the host.
    pub unsafe fn message(&self) -> Option<String> {
        if self.message.is_null() || self.message_length == 0 {
            return None;
        }
        let len = self.message_length.min(self.message_capacity);
        // SAFETY: the caller guarantees `message` points to
        // `message_capacity` readable bytes; `len` is clamped to it.
        let bytes = std::slice::from_raw_parts(self.message as *const u8, len);
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Host API table passed to the plugin entry point.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhHostApiV1 {
    /// Size of this structure in bytes.
    pub struct_size: u32,
    /// Host ABI major version.
    pub abi_major: u32,
    /// Host ABI minor version.
    pub abi_minor: u32,
    /// Host log callback.
    pub log: unsafe extern "C" fn(level: u32, message: RhStr),
}

/// Per-unit host callbacks injected at unit creation.
///
/// The pointer is valid until the unit is destroyed. All callbacks are
/// thread-safe and may be called from any thread that can access the unit.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhHostUnitV1 {
    /// Size of this structure in bytes.
    pub struct_size: u32,
    /// Host ABI major version.
    pub abi_major: u32,
    /// Host ABI minor version.
    pub abi_minor: u32,
    /// Opaque host unit context passed back to callbacks.
    pub userdata: *mut c_void,
    /// Current deterministic clock value in nanoseconds.
    pub now_ns: unsafe extern "C" fn(userdata: *mut c_void) -> u64,
    /// Emit a trace event.
    pub trace_emit: unsafe extern "C" fn(userdata: *mut c_void, category: RhStr, message: RhStr),
    /// DMA read from guest memory into `buf`.
    pub dma_read: unsafe extern "C" fn(
        userdata: *mut c_void,
        addr: u64,
        buf: *mut u8,
        len: usize,
        err: *mut RhErrorV1,
    ) -> i32,
    /// DMA write from `data` to guest memory.
    pub dma_write: unsafe extern "C" fn(
        userdata: *mut c_void,
        addr: u64,
        data: *const u8,
        len: usize,
        err: *mut RhErrorV1,
    ) -> i32,
    /// Set the level of one of the unit's IRQ source lines.
    pub irq_set: unsafe extern "C" fn(
        userdata: *mut c_void,
        line: u32,
        level: u32,
        err: *mut RhErrorV1,
    ) -> i32,
}

/// Unit/class operation vtable.
///
/// `create` and `destroy` are mandatory. Optional operations return
/// `RH_OK`/`RH_ERR_NOT_SUPPORTED` and use `err` for the message buffer.
/// `create`/`destroy` are `Option` so a malformed table containing null
/// pointers is represented without constructing an invalid Rust function
/// pointer; the host rejects `None` before any callback is invoked. This has
/// the same C layout as the raw function pointers in the v1 header.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhUnitOpsV1 {
    /// Size of this structure in bytes.
    pub struct_size: u32,
    /// Create one unit instance from JSON config; returns an opaque handle.
    pub create: Option<
        unsafe extern "C" fn(
            id: RhStr,
            config_json: RhStr,
            host: *const RhHostUnitV1,
            err: *mut RhErrorV1,
        ) -> *mut c_void,
    >,
    /// Destroy a unit handle. Must not be called twice.
    pub destroy: Option<unsafe extern "C" fn(unit: *mut c_void)>,
    /// Validate a config JSON object without instantiating the unit.
    pub validate_config:
        Option<unsafe extern "C" fn(config_json: RhStr, err: *mut RhErrorV1) -> i32>,
    /// Called after host resources (buses/IRQ lines) are bound.
    pub realize: Option<unsafe extern "C" fn(unit: *mut c_void, err: *mut RhErrorV1) -> i32>,
    /// Reset the unit to its initial state.
    pub reset: Option<unsafe extern "C" fn(unit: *mut c_void, err: *mut RhErrorV1) -> i32>,
    /// Read an MMIO register value.
    pub mmio_read: Option<
        unsafe extern "C" fn(
            unit: *mut c_void,
            offset: u64,
            size: u32,
            value_out: *mut u64,
            err: *mut RhErrorV1,
        ) -> i32,
    >,
    /// Write an MMIO register value.
    pub mmio_write: Option<
        unsafe extern "C" fn(
            unit: *mut c_void,
            offset: u64,
            size: u32,
            value: u64,
            err: *mut RhErrorV1,
        ) -> i32,
    >,
    /// Size of the unit's MMIO window in bytes (required when ADDRESSABLE).
    pub mmio_size: Option<unsafe extern "C" fn(unit: *mut c_void) -> u64>,
}

/// One plugin class descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhClassDescV1 {
    /// Size of this structure in bytes.
    pub struct_size: u32,
    /// ABI major version implemented by the plugin.
    pub abi_major: u32,
    /// ABI minor version implemented by the plugin.
    pub abi_minor: u32,
    /// Canonical manifest kind.
    pub kind: RhStr,
    /// Component version string (SemVer).
    pub version: RhStr,
    /// Component category constant.
    pub category: u32,
    /// Role bitmask.
    pub roles: u32,
    /// Capability bitmask (matching `UnitCaps`).
    pub caps: u32,
    /// Fidelity bitmask.
    pub fidelities: u32,
    /// 1 when at most one instance is allowed per domain.
    pub singleton: u32,
    /// Concurrency declaration constant.
    pub concurrency: u32,
    /// Optional draft-07 JSON schema bytes.
    pub config_schema: RhStr,
    /// Comma-separated IRQ source port names (default `irq`).
    pub irq_ports: RhStr,
    /// Operation vtable.
    pub ops: *const RhUnitOpsV1,
    /// Optional JSON array of profile descriptors
    /// (`[{"name": ..., "aliases": [...], "summary": ...}]`).
    ///
    /// Append-only extension: plugins compiled against the original v1 layout
    /// report a smaller `struct_size` and are treated as having no profiles.
    pub profiles: RhStr,
}

/// Minimum `RhClassDescV1::struct_size` accepted by the host (the original v1
/// layout without the appended `profiles` field).
pub const RH_CLASS_DESC_V1_BASE_SIZE: usize = std::mem::offset_of!(RhClassDescV1, profiles);

/// End offset of the optional `profiles` field in `RhClassDescV1`; plugins with
/// `struct_size` at least this large provide a readable `profiles` view.
pub const RH_CLASS_DESC_V1_PROFILES_END: usize =
    std::mem::offset_of!(RhClassDescV1, profiles) + std::mem::size_of::<RhStr>();

/// Plugin-wide metadata and class table returned by the entry function.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RhPluginV1 {
    /// Size of this structure in bytes.
    pub struct_size: u32,
    /// Plugin ABI major version.
    pub abi_major: u32,
    /// Plugin ABI minor version.
    pub abi_minor: u32,
    /// Plugin/package name.
    pub name: RhStr,
    /// Plugin/package version.
    pub version: RhStr,
    /// Number of class descriptors.
    pub class_count: u32,
    /// Pointer to `class_count` class descriptors.
    pub classes: *const RhClassDescV1,
}

// Operation/class/plugin tables are immutable static data exposed by the
// plugin for the lifetime of the loaded library; function pointers are
// thread-safe. Mark them Send/Sync so Rust plugins can store them in statics.
// SAFETY: the tables are immutable for the loaded library's lifetime.
unsafe impl Send for RhUnitOpsV1 {}
// SAFETY: shared access only reads immutable function pointers.
unsafe impl Sync for RhUnitOpsV1 {}
// SAFETY: class descriptors are immutable static plugin metadata.
unsafe impl Send for RhClassDescV1 {}
// SAFETY: shared access only reads immutable descriptor fields.
unsafe impl Sync for RhClassDescV1 {}
// SAFETY: plugin metadata is immutable for the plugin's static lifetime.
unsafe impl Send for RhPluginV1 {}
// SAFETY: shared access only reads immutable plugin metadata.
unsafe impl Sync for RhPluginV1 {}

/// Dynamic plugin entry function exported as `rh_plugin_entry_v1`.
pub type RhPluginEntryV1 =
    unsafe extern "C" fn(host: *const RhHostApiV1, err: *mut RhErrorV1) -> *const RhPluginV1;

/// Check host/plugin ABI compatibility.
///
/// Policy: ABI major must be equal and plugin minor must be <= host minor.
/// `RhPluginV1::version` / `RhClassDescV1::version` are strict SemVer metadata
/// validated separately at load and are not used for ABI compatibility.
// The host minor is currently 0; keep the forward-compatible comparison and
// silence the lint until a minor bump exists.
#[allow(clippy::absurd_extreme_comparisons)]
pub fn abi_compatible(plugin_major: u32, plugin_minor: u32) -> bool {
    plugin_major == RH_PLUGIN_ABI_MAJOR && plugin_minor <= RH_PLUGIN_ABI_MINOR
}
