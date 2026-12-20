//! Host loader for RhetSim dynamic component plugins (ABI v1).
//!
//! The loader opens a `cdylib` with `dlopen`, calls its
//! [`rh_plugin_entry_v1`](rhetsim_plugin_abi::RH_PLUGIN_ENTRY_SYMBOL) entry,
//! validates the exported class metadata and converts each class into the
//! same [`ComponentClass`] used by built-in components
//! (`ComponentSource::External`). Unit handles are wrapped in a host `Unit`
//! implementation that bridges MMIO, IRQ, DMA, clock, trace and config
//! validation callbacks.

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ComponentSource,
    ProfileDescriptor,
};
use rhetsim_kit::Clock;
use rhetsim_plugin_abi::*;
use std::collections::BTreeSet;
use std::ffi::{c_void, CString};
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_PLUGIN_CLASSES: u32 = 256;
const MAX_PLUGIN_TEXT_BYTES: usize = 1 << 20;

/// Loader error with the plugin path and a human-readable message.
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    /// `dlopen` failed.
    #[error("open plugin '{path}': {message}")]
    Open {
        /// Plugin path.
        path: String,
        /// Dynamic loader error.
        message: String,
    },
    /// Entry symbol lookup failed.
    #[error("missing plugin symbol '{symbol}' in '{path}'")]
    MissingSymbol {
        /// Plugin path.
        path: String,
        /// Required symbol.
        symbol: &'static str,
    },
    /// ABI/version negotiation failed.
    #[error("plugin ABI mismatch for '{path}': {message}")]
    Version {
        /// Plugin path.
        path: String,
        /// Detail.
        message: String,
    },
    /// The plugin returned invalid metadata or failed a call.
    #[error("invalid plugin '{path}': {message}")]
    Invalid {
        /// Plugin path.
        path: String,
        /// Detail.
        message: String,
    },
    /// The plugin returned an error from a class operation.
    #[error("plugin '{path}' error: {message}")]
    Plugin {
        /// Plugin path.
        path: String,
        /// Detail.
        message: String,
    },
}

/// Result alias for loader operations.
pub type PluginResult<T> = Result<T, PluginError>;

/// Loaded dynamic library handle.
pub struct PluginLibrary {
    path: PathBuf,
    handle: *mut c_void,
}

// The plugin table/ops are immutable after load and host callbacks are
// thread-safe (CK-TS1); the dlopen handle itself is only used for dlclose on
// the last Arc drop.
// SAFETY: the library handle is immutable shared state and dlclose runs only
// on the final Arc drop.
unsafe impl Send for PluginLibrary {}
// SAFETY: shared access only reads immutable metadata and calls thread-safe
// plugin entry points.
unsafe impl Sync for PluginLibrary {}

impl PluginLibrary {
    #[cfg(unix)]
    fn open(path: &Path) -> PluginResult<Self> {
        let display = path.display().to_string();
        let c_path =
            CString::new(path.to_string_lossy().as_bytes()).map_err(|error| PluginError::Open {
                path: display.clone(),
                message: format!("path contains NUL: {error}"),
            })?;
        // SAFETY: `c_path` is a NUL-terminated C string valid for the call.
        let handle = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            let message = unsafe { dlerror_string() };
            return Err(PluginError::Open {
                path: display,
                message,
            });
        }
        Ok(Self {
            path: path.to_path_buf(),
            handle,
        })
    }

    #[cfg(not(unix))]
    fn open(path: &Path) -> PluginResult<Self> {
        Err(PluginError::Open {
            path: path.display().to_string(),
            message: "dynamic plugins require a unix platform".to_string(),
        })
    }

    #[cfg(unix)]
    fn symbol(&self, name: &str) -> Option<*mut c_void> {
        let c_name = CString::new(name).ok()?;
        // SAFETY: `self.handle` came from `dlopen` and is live while `self`
        // exists; `c_name` is a NUL-terminated string valid for the call.
        unsafe {
            // Clear any stale loader error before dlsym.
            let _ = libc::dlerror();
            let pointer = libc::dlsym(self.handle, c_name.as_ptr());
            if pointer.is_null() {
                None
            } else {
                Some(pointer)
            }
        }
    }

    #[cfg(not(unix))]
    fn symbol(&self, _name: &str) -> Option<*mut c_void> {
        None
    }

    /// Path this library was loaded from.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
unsafe fn dlerror_string() -> String {
    // SAFETY: `dlerror` returns a NUL-terminated static loader-owned string,
    // valid until the next loader call; it is copied immediately.
    let pointer = libc::dlerror();
    if pointer.is_null() {
        return "unknown dynamic loader error".to_string();
    }
    std::ffi::CStr::from_ptr(pointer)
        .to_string_lossy()
        .into_owned()
}

impl Drop for PluginLibrary {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` was returned by `dlopen` and this is the final
            // owner; it is not used after `dlclose`.
            unsafe {
                libc::dlclose(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

/// One loaded plugin and its converted component classes.
pub struct LoadedPlugin {
    /// Plugin/package name reported by the plugin.
    pub name: String,
    /// Plugin/package version reported by the plugin.
    pub version: String,
    /// Plugin ABI major version.
    pub abi_major: u32,
    /// Plugin ABI minor version.
    pub abi_minor: u32,
    /// Plugin path.
    pub path: PathBuf,
    /// Library handle kept alive by this plugin and its classes.
    pub library: Arc<PluginLibrary>,
    /// Component classes ready for a `ComponentCatalog`.
    pub classes: Vec<ComponentClass>,
}

impl std::fmt::Debug for LoadedPlugin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LoadedPlugin")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("abi_major", &self.abi_major)
            .field("abi_minor", &self.abi_minor)
            .field("path", &self.path)
            .field(
                "classes",
                &self
                    .classes
                    .iter()
                    .map(|class| class.kind.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl LoadedPlugin {
    /// Insert all classes into `catalog`.
    pub fn insert_into(&self, catalog: &mut rhetsim_kit::ComponentCatalog) -> PluginResult<()> {
        for class in &self.classes {
            catalog
                .insert(class.clone())
                .map_err(|error| PluginError::Invalid {
                    path: self.path.display().to_string(),
                    message: error.to_string(),
                })?;
        }
        Ok(())
    }

    /// Find a loaded class by kind.
    pub fn class(&self, kind: &str) -> Option<&ComponentClass> {
        self.classes.iter().find(|class| class.kind == kind)
    }
}

/// Load and validate a dynamic plugin from `path`.
pub fn load_plugin(path: impl AsRef<Path>) -> PluginResult<LoadedPlugin> {
    let path = path.as_ref();
    let display = path.display().to_string();
    let library = Arc::new(PluginLibrary::open(path)?);
    let Some(symbol) = library.symbol(RH_PLUGIN_ENTRY_SYMBOL) else {
        return Err(PluginError::MissingSymbol {
            path: display,
            symbol: RH_PLUGIN_ENTRY_SYMBOL,
        });
    };
    // SAFETY: `symbol` came from `dlsym`; the plugin declares its entry
    // signature in the ABI contract, and `RhPluginEntryV1` is a plain fn
    // pointer with the same representation as `*mut c_void`.
    let entry: RhPluginEntryV1 = unsafe { std::mem::transmute_copy(&symbol) };
    let host_api = RhHostApiV1 {
        struct_size: size_of::<RhHostApiV1>() as u32,
        abi_major: RH_PLUGIN_ABI_MAJOR,
        abi_minor: RH_PLUGIN_ABI_MINOR,
        log: host_log,
    };
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    // SAFETY: `entry` is the plugin's declared entry function and `host_api`
    // is a static v1 host table; `error` is an owned out-buffer.
    let plugin_ptr = unsafe { entry(&host_api, &mut error) };
    if plugin_ptr.is_null() {
        let code = if error.code == 0 {
            RH_ERR_INTERNAL
        } else {
            error.code
        };
        let message = take_error(&error, "plugin entry returned null");
        return Err(if code == RH_ERR_VERSION {
            PluginError::Version {
                path: display,
                message,
            }
        } else {
            PluginError::Invalid {
                path: display,
                message,
            }
        });
    }
    // SAFETY: a non-null `plugin_ptr` points to a plugin-owned RhPluginV1
    // that the plugin keeps alive for the lifetime of the host process
    // (ABI v1 lifetime contract, CK-PL1).
    let plugin = unsafe { &*plugin_ptr };
    validate_headers(
        path,
        &display,
        plugin.struct_size as usize,
        size_of::<RhPluginV1>(),
    )?;
    if !abi_compatible(plugin.abi_major, plugin.abi_minor) {
        return Err(PluginError::Version {
            path: display,
            message: format!(
                "plugin ABI {}.{} is not compatible with host ABI {}.{}",
                plugin.abi_major, plugin.abi_minor, RH_PLUGIN_ABI_MAJOR, RH_PLUGIN_ABI_MINOR
            ),
        });
    }
    validate_str_view(plugin.name, "plugin name", &display)?;
    validate_str_view(plugin.version, "plugin version", &display)?;
    // SAFETY: `plugin.name` points into the plugin-owned table, valid for
    // the host-process lifetime (CK-PL1); `to_str` copies immediately.
    let name = unsafe { plugin.name.to_str() }
        .map_err(|error| invalid(&display, format!("plugin name is not UTF-8: {error}")))?
        .to_string();
    // SAFETY: same lifetime contract as `plugin.name`.
    let version = unsafe { plugin.version.to_str() }
        .map_err(|error| invalid(&display, format!("plugin version is not UTF-8: {error}")))?
        .to_string();
    if name.is_empty() || version.is_empty() {
        return Err(invalid(&display, "plugin name/version must not be empty"));
    }
    let class_count = plugin.class_count as usize;
    if class_count == 0 || plugin.classes.is_null() {
        return Err(invalid(&display, "plugin exports no classes"));
    }
    if plugin.class_count > MAX_PLUGIN_CLASSES {
        return Err(invalid(
            &display,
            format!(
                "plugin exports {} classes (limit {MAX_PLUGIN_CLASSES})",
                plugin.class_count
            ),
        ));
    }
    // SAFETY: `plugin.classes` points to `class_count` readable class
    // entries owned by the plugin for the host-process lifetime; the count
    // was clamped above against the ABI limit. Entries are read through the
    // plugin-declared structure stride so plugins built against older,
    // smaller v1 descriptors (before the appended `profiles` field) remain
    // readable without touching memory past their declared struct_size.
    let classes_ptr = plugin.classes as *const u8;
    // SAFETY: `plugin.classes` is non-null and points to plugin-owned readable
    // memory; the first field is the descriptor structure size.
    let stride = unsafe { std::ptr::read_unaligned(plugin.classes as *const u32) } as usize;
    validate_headers(path, &display, stride, RH_CLASS_DESC_V1_BASE_SIZE)?;
    let mut classes = Vec::with_capacity(class_count);
    let mut seen = BTreeSet::new();
    for index in 0..class_count {
        let offset = index
            .checked_mul(stride)
            .ok_or_else(|| invalid(&display, "plugin class table offset overflow"))?;
        // SAFETY: within the plugin-owned class table; `stride` was accepted
        // for the first entry and each entry is validated to match it.
        let entry_ptr = unsafe { classes_ptr.add(offset) };
        // SAFETY: `entry_ptr` addresses the plugin-owned class descriptor.
        let desc_size = unsafe { std::ptr::read_unaligned(entry_ptr as *const u32) } as usize;
        if desc_size != stride {
            return Err(invalid(
                &display,
                format!(
                    "class {index} structure size {desc_size} differs from table stride {stride}"
                ),
            ));
        }
        // SAFETY: `entry_ptr` points to `desc_size` readable bytes owned by
        // the plugin for the host-process lifetime.
        let desc = unsafe { read_class_desc(entry_ptr, desc_size) };
        if !abi_compatible(desc.abi_major, desc.abi_minor) {
            return Err(PluginError::Version {
                path: display.clone(),
                message: format!(
                    "class ABI {}.{} is not compatible with host ABI {}.{}",
                    desc.abi_major, desc.abi_minor, RH_PLUGIN_ABI_MAJOR, RH_PLUGIN_ABI_MINOR
                ),
            });
        }
        let class = convert_class(&library, &display, &desc)?;
        if !seen.insert(class.kind.clone()) {
            return Err(invalid(
                &display,
                format!("duplicate plugin class kind '{}'", class.kind),
            ));
        }
        classes.push(class);
    }
    Ok(LoadedPlugin {
        name,
        version,
        abi_major: plugin.abi_major,
        abi_minor: plugin.abi_minor,
        path: path.to_path_buf(),
        library,
        classes,
    })
}

fn invalid(path: &str, message: impl Into<String>) -> PluginError {
    PluginError::Invalid {
        path: path.to_string(),
        message: message.into(),
    }
}

fn validate_str_view(raw: RhStr, field: &str, display: &str) -> PluginResult<()> {
    if raw.len > MAX_PLUGIN_TEXT_BYTES {
        return Err(invalid(
            display,
            format!(
                "{field} length {} exceeds the {MAX_PLUGIN_TEXT_BYTES} byte limit",
                raw.len
            ),
        ));
    }
    if raw.len > 0 && raw.data.is_null() {
        return Err(invalid(display, format!("{field} has a null data pointer")));
    }
    Ok(())
}

fn validate_headers(
    path: &Path,
    display: &str,
    actual_size: usize,
    required_size: usize,
) -> PluginResult<()> {
    if actual_size < required_size {
        return Err(invalid(
            display,
            format!(
                "structure size {actual_size} is smaller than required {required_size} in {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn take_error(error: &RhErrorV1, fallback: &str) -> String {
    // SAFETY: `error` is the owned error out-buffer filled by the failed
    // plugin call immediately before this read.
    unsafe { error.message() }
        .filter(|message| !message.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

unsafe extern "C" fn host_log(level: u32, message: RhStr) {
    // SAFETY: the plugin passes a borrowed string view valid for the
    // callback duration; the copy owns the result.
    let text = unsafe { message.to_string_lossy() };
    match level {
        RH_LOG_ERROR => tracing::error!(target: "rhetsim.plugin", "{text}"),
        RH_LOG_WARN => tracing::warn!(target: "rhetsim.plugin", "{text}"),
        RH_LOG_INFO => tracing::info!(target: "rhetsim.plugin", "{text}"),
        RH_LOG_DEBUG => tracing::debug!(target: "rhetsim.plugin", "{text}"),
        _ => tracing::trace!(target: "rhetsim.plugin", "{text}"),
    }
}

#[derive(Debug, Clone, Copy)]
struct UnitOps {
    create: unsafe extern "C" fn(
        id: RhStr,
        config_json: RhStr,
        host: *const RhHostUnitV1,
        err: *mut RhErrorV1,
    ) -> *mut c_void,
    destroy: unsafe extern "C" fn(unit: *mut c_void),
    validate_config: Option<unsafe extern "C" fn(config_json: RhStr, err: *mut RhErrorV1) -> i32>,
    realize: Option<unsafe extern "C" fn(unit: *mut c_void, err: *mut RhErrorV1) -> i32>,
    reset: Option<unsafe extern "C" fn(unit: *mut c_void, err: *mut RhErrorV1) -> i32>,
    mmio_read: Option<
        unsafe extern "C" fn(
            unit: *mut c_void,
            offset: u64,
            size: u32,
            value_out: *mut u64,
            err: *mut RhErrorV1,
        ) -> i32,
    >,
    mmio_write: Option<
        unsafe extern "C" fn(
            unit: *mut c_void,
            offset: u64,
            size: u32,
            value: u64,
            err: *mut RhErrorV1,
        ) -> i32,
    >,
    mmio_size: Option<unsafe extern "C" fn(unit: *mut c_void) -> u64>,
}

impl UnitOps {
    fn from_abi(ops: &RhUnitOpsV1) -> Self {
        Self {
            create: ops.create,
            destroy: ops.destroy,
            validate_config: ops.validate_config,
            realize: ops.realize,
            reset: ops.reset,
            mmio_read: ops.mmio_read,
            mmio_write: ops.mmio_write,
            mmio_size: ops.mmio_size,
        }
    }
}

fn parse_category(value: u32) -> Result<ComponentCategory, String> {
    let category = match value {
        RH_CATEGORY_ACCELERATOR => ComponentCategory::Accelerator,
        RH_CATEGORY_MEMORY => ComponentCategory::Memory,
        RH_CATEGORY_INTERRUPT_CONTROLLER => ComponentCategory::InterruptController,
        RH_CATEGORY_IO => ComponentCategory::Io,
        RH_CATEGORY_CACHE => ComponentCategory::Cache,
        RH_CATEGORY_STORAGE => ComponentCategory::Storage,
        RH_CATEGORY_NET => ComponentCategory::Net,
        RH_CATEGORY_CHAR => ComponentCategory::Char,
        RH_CATEGORY_MISC => ComponentCategory::Misc,
        RH_CATEGORY_CPU => return Err("CPU classes are not supported by ABI v1".to_string()),
        RH_CATEGORY_BUS => return Err("bus classes are not supported by ABI v1".to_string()),
        other => return Err(format!("unknown category value {other}")),
    };
    Ok(category)
}

fn parse_roles(mask: u32) -> Result<Vec<ComponentRole>, String> {
    let unsupported = mask & !RH_ROLES_SUPPORTED_V1;
    if unsupported != 0 {
        return Err(format!(
            "unsupported role bits {unsupported:#x} in ABI v1 (supported: {RH_ROLES_SUPPORTED_V1:#x})"
        ));
    }
    if mask == 0 {
        return Err("class must declare at least one role".to_string());
    }
    let mut roles = Vec::new();
    if mask & RH_ROLE_MMIO_DEVICE != 0 {
        roles.push(ComponentRole::MmioDevice);
    }
    if mask & RH_ROLE_IRQ_SOURCE != 0 {
        roles.push(ComponentRole::IrqSource);
    }
    if mask & RH_ROLE_DMA_INITIATOR != 0 {
        roles.push(ComponentRole::DmaInitiator);
    }
    if mask & RH_ROLE_MEMORY != 0 {
        roles.push(ComponentRole::Memory);
    }
    if mask & RH_ROLE_IRQ_PROVIDER != 0 {
        roles.push(ComponentRole::IrqProvider);
    }
    if mask & RH_ROLE_TIMER_SOURCE != 0 {
        roles.push(ComponentRole::TimerSource);
    }
    if mask & RH_ROLE_BOOT_PROTOCOL != 0 {
        roles.push(ComponentRole::BootProtocol);
    }
    if mask & RH_ROLE_SYSTEM_DESCRIBER != 0 {
        roles.push(ComponentRole::SystemDescriber);
    }
    if mask & RH_ROLE_MAIN_MEMORY != 0 {
        roles.push(ComponentRole::MainMemory);
    }
    if mask & RH_ROLE_CONSOLE != 0 {
        roles.push(ComponentRole::Console);
    }
    if mask & RH_ROLE_SHUTDOWN_SINK != 0 {
        roles.push(ComponentRole::ShutdownSink);
    }
    if mask & RH_ROLE_DEBUGGABLE != 0 {
        roles.push(ComponentRole::Debuggable);
    }
    Ok(roles)
}

fn parse_caps(mask: u32) -> Result<UnitCaps, String> {
    let unsupported = mask & !RH_CAPS_SUPPORTED_V1;
    if unsupported != 0 {
        return Err(format!(
            "unsupported capability bits {unsupported:#x} in ABI v1 (supported: {RH_CAPS_SUPPORTED_V1:#x})"
        ));
    }
    let mut caps = UnitCaps::empty();
    if mask & RH_CAP_ADDRESSABLE != 0 {
        caps |= UnitCaps::ADDRESSABLE;
    }
    if mask & RH_CAP_IRQ_SOURCE != 0 {
        caps |= UnitCaps::IRQ_SOURCE;
    }
    Ok(caps)
}

fn parse_fidelities(mask: u32) -> Result<Vec<FidelityLevel>, String> {
    if mask == 0 {
        return Err("class must declare at least one fidelity".to_string());
    }
    let known = RH_FIDELITY_FUNCTIONAL
        | RH_FIDELITY_ANALYTICAL
        | RH_FIDELITY_LOOSE
        | RH_FIDELITY_APPROXIMATE
        | RH_FIDELITY_CYCLE_ACCURATE;
    let unknown = mask & !known;
    if unknown != 0 {
        return Err(format!("unknown fidelity bits {unknown:#x}"));
    }
    let mut levels = Vec::new();
    for (bit, level) in [
        (RH_FIDELITY_FUNCTIONAL, FidelityLevel::Functional),
        (RH_FIDELITY_ANALYTICAL, FidelityLevel::Analytical),
        (RH_FIDELITY_LOOSE, FidelityLevel::Loose),
        (RH_FIDELITY_APPROXIMATE, FidelityLevel::Approximate),
        (RH_FIDELITY_CYCLE_ACCURATE, FidelityLevel::CycleAccurate),
    ] {
        if mask & bit != 0 {
            levels.push(level);
        }
    }
    Ok(levels)
}

fn parse_irq_ports(caps: UnitCaps, raw: RhStr, display: &str) -> Result<Vec<String>, PluginError> {
    if !caps.contains(UnitCaps::IRQ_SOURCE) {
        return Ok(Vec::new());
    }
    validate_str_view(raw, "irq_ports", display)?;
    // SAFETY: `raw` came from the converted class table and is valid for
    // the duration of the conversion call; `to_str` copies immediately.
    let text = unsafe { raw.to_str() }
        .map_err(|error| invalid(display, format!("irq_ports is not UTF-8: {error}")))?;
    let ports: Vec<String> = if text.trim().is_empty() {
        vec!["irq".to_string()]
    } else {
        text.split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect()
    };
    if ports.is_empty() {
        return Err(invalid(
            display,
            "IRQ_SOURCE class must declare a non-empty irq_ports list",
        ));
    }
    Ok(ports)
}

fn irq_descs(ports: &[String]) -> Vec<IrqSourceDesc> {
    ports
        .iter()
        .map(|name| IrqSourceDesc {
            name: name.clone(),
            kind: IrqKind::LevelSensitive,
        })
        .collect()
}

/// Read one class descriptor from plugin memory, honoring its declared
/// `struct_size` so appended fields are optional for older plugins.
///
/// # Safety
///
/// `entry` must point to `struct_size` readable bytes owned by the plugin for
/// the host-process lifetime, and `struct_size` must be at least
/// [`RH_CLASS_DESC_V1_BASE_SIZE`].
unsafe fn read_class_desc(entry: *const u8, struct_size: usize) -> RhClassDescV1 {
    unsafe fn field<T>(entry: *const u8, offset: usize) -> T {
        // SAFETY: caller guarantees the field lies within the readable prefix.
        unsafe { entry.add(offset).cast::<T>().read_unaligned() }
    }
    let profiles = if struct_size >= RH_CLASS_DESC_V1_PROFILES_END {
        // SAFETY: the optional trailing profiles field is within struct_size.
        unsafe { field::<RhStr>(entry, offset_of!(RhClassDescV1, profiles)) }
    } else {
        RhStr::empty()
    };
    // SAFETY: all prefix offsets are below RH_CLASS_DESC_V1_BASE_SIZE, which
    // the caller guarantees is readable.
    unsafe {
        RhClassDescV1 {
            struct_size: field(entry, offset_of!(RhClassDescV1, struct_size)),
            abi_major: field(entry, offset_of!(RhClassDescV1, abi_major)),
            abi_minor: field(entry, offset_of!(RhClassDescV1, abi_minor)),
            kind: field(entry, offset_of!(RhClassDescV1, kind)),
            version: field(entry, offset_of!(RhClassDescV1, version)),
            category: field(entry, offset_of!(RhClassDescV1, category)),
            roles: field(entry, offset_of!(RhClassDescV1, roles)),
            caps: field(entry, offset_of!(RhClassDescV1, caps)),
            fidelities: field(entry, offset_of!(RhClassDescV1, fidelities)),
            singleton: field(entry, offset_of!(RhClassDescV1, singleton)),
            concurrency: field(entry, offset_of!(RhClassDescV1, concurrency)),
            config_schema: field(entry, offset_of!(RhClassDescV1, config_schema)),
            irq_ports: field(entry, offset_of!(RhClassDescV1, irq_ports)),
            ops: field(entry, offset_of!(RhClassDescV1, ops)),
            profiles,
        }
    }
}

fn convert_class(
    library: &Arc<PluginLibrary>,
    display: &str,
    desc: &RhClassDescV1,
) -> PluginResult<ComponentClass> {
    validate_str_view(desc.kind, "class kind", display)?;
    validate_str_view(desc.version, "class version", display)?;
    validate_str_view(desc.config_schema, "class config_schema", display)?;
    // SAFETY: `desc.kind` points into the plugin-owned class entry, valid
    // for the host-process lifetime (CK-PL1).
    let kind = unsafe { desc.kind.to_str() }
        .map_err(|error| invalid(display, format!("kind is not UTF-8: {error}")))?
        .to_string();
    // SAFETY: same lifetime contract as `desc.kind`.
    let version = unsafe { desc.version.to_str() }
        .map_err(|error| invalid(display, format!("version is not UTF-8: {error}")))?
        .to_string();
    if kind.is_empty() || version.is_empty() {
        return Err(invalid(display, "class kind/version must not be empty"));
    }
    let category = parse_category(desc.category).map_err(|error| invalid(display, error))?;
    let roles = parse_roles(desc.roles).map_err(|error| invalid(display, error))?;
    let caps = parse_caps(desc.caps).map_err(|error| invalid(display, error))?;
    let fidelities = parse_fidelities(desc.fidelities).map_err(|error| invalid(display, error))?;
    if desc.singleton > 1 {
        return Err(invalid(display, "singleton must be 0 or 1"));
    }
    if !matches!(
        desc.concurrency,
        RH_CONCURRENCY_THREAD_SAFE | RH_CONCURRENCY_HOST_LOCKED
    ) {
        return Err(invalid(
            display,
            format!(
                "unsupported concurrency declaration {} (ABI v1 accepts THREAD_SAFE or HOST_LOCKED)",
                desc.concurrency
            ),
        ));
    }
    if desc.ops.is_null() {
        return Err(invalid(display, "class ops vtable is null"));
    }
    // SAFETY: `desc.ops` points to the plugin-owned v1 ops table, valid for
    // the host-process lifetime (CK-PL1); it is read-only here.
    let ops_ptr = unsafe { &*desc.ops };
    validate_headers(
        Path::new(&kind),
        display,
        ops_ptr.struct_size as usize,
        size_of::<RhUnitOpsV1>(),
    )?;
    if (ops_ptr.create as usize) == 0 || (ops_ptr.destroy as usize) == 0 {
        return Err(invalid(
            display,
            format!("class '{kind}': ops create/destroy must not be null"),
        ));
    }
    let ops = UnitOps::from_abi(ops_ptr);
    if caps.contains(UnitCaps::ADDRESSABLE)
        && (ops.mmio_read.is_none() || ops.mmio_write.is_none() || ops.mmio_size.is_none())
    {
        return Err(invalid(
            display,
            format!("class '{kind}': ADDRESSABLE requires mmio_read, mmio_write and mmio_size ops"),
        ));
    }
    let irq_ports = parse_irq_ports(caps, desc.irq_ports, display)?;
    let profiles = parse_profiles(desc.profiles, display)?;
    let schema = if desc.config_schema.is_empty() {
        None
    } else {
        // SAFETY: `desc.config_schema` points into the plugin-owned class
        // entry, valid for the host-process lifetime (CK-PL1).
        let text = unsafe { desc.config_schema.to_str() }
            .map_err(|error| invalid(display, format!("config_schema is not UTF-8: {error}")))?
            .to_string();
        Some(text)
    };
    let leaked_kind: &'static str = Box::leak(kind.clone().into_boxed_str());
    let library_for_validator = Arc::clone(library);
    let validate_op = ops.validate_config;
    let library_for_factory = Arc::clone(library);
    let irq_for_factory = irq_ports;
    let mut builder = ComponentClass::builder(kind.clone(), category)
        .version(version)
        .roles(&roles)
        .caps(caps)
        .fidelities(&fidelities)
        .singleton(desc.singleton == 1)
        .source(ComponentSource::External)
        .profiles(&profiles)
        .config_validator(move |value| {
            validate_external_config(validate_op, &library_for_validator, value, leaked_kind)
        })
        .unit_factory(move |ctx| {
            create_plugin_unit(
                ctx,
                leaked_kind,
                ops,
                irq_for_factory.clone(),
                caps,
                Arc::clone(&library_for_factory),
            )
        });
    if let Some(schema) = schema {
        builder = builder.schema(schema);
    }
    builder
        .build()
        .map_err(|error: ComponentError| PluginError::Invalid {
            path: display.to_string(),
            message: format!("class '{kind}': {error}"),
        })
}

fn parse_profiles(raw: RhStr, display: &str) -> PluginResult<Vec<ProfileDescriptor>> {
    validate_str_view(raw, "class profiles", display)?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    // SAFETY: `raw` was validated above to be a readable plugin-owned view;
    // `to_str` copies immediately.
    let text = unsafe { raw.to_str() }
        .map_err(|error| invalid(display, format!("profiles is not UTF-8: {error}")))?
        .to_string();
    let profiles: Vec<ProfileDescriptor> = serde_json::from_str(&text)
        .map_err(|error| invalid(display, format!("profiles is not valid JSON: {error}")))?;
    let mut names = BTreeSet::new();
    for profile in &profiles {
        if profile.name.is_empty() {
            return Err(invalid(display, "profile name must not be empty"));
        }
        if !names.insert(profile.name.as_str()) {
            return Err(invalid(
                display,
                format!("duplicate profile name '{}'", profile.name),
            ));
        }
    }
    Ok(profiles)
}

fn validate_external_config(
    validate: Option<unsafe extern "C" fn(RhStr, *mut RhErrorV1) -> i32>,
    _library: &Arc<PluginLibrary>,
    value: &serde_json::Value,
    kind: &'static str,
) -> Result<(), String> {
    if !value.is_null() && !value.is_object() {
        return Err("config must be a JSON object".to_string());
    }
    let Some(validate) = validate else {
        return Ok(());
    };
    let empty = serde_json::Value::Object(serde_json::Map::new());
    let json = serde_json::to_string(if value.is_null() { &empty } else { value })
        .map_err(|error| format!("serialize config for validation: {error}"))?;
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    // SAFETY: `validate` is the plugin's declared class validator and both
    // arguments are valid for the call (`json` is host-owned, `error` is an
    // owned out-buffer).
    let status = unsafe { validate(RhStr::from_str(&json), &mut error) };
    let code = if error.code != 0 { error.code } else { status };
    if code == RH_OK {
        Ok(())
    } else {
        Err(format!(
            "plugin class '{kind}' rejected config: {}",
            take_error(&error, &format!("error code {code}"))
        ))
    }
}

struct HostState {
    mem_bus: Option<Arc<MemBus>>,
    irq_lines: Vec<Option<IrqLine>>,
}

struct HostEnv {
    api: RhHostUnitV1,
    kind: String,
    unit: String,
    clock: Clock,
    /// Security world the host unit was realized in; enforced on DMA.
    world: rhetsim_kit::security::SecurityWorld,
    trace_sink: Option<Arc<dyn rhetsim_kit::TraceSink>>,
    state: Mutex<HostState>,
}

impl HostEnv {
    fn new(
        kind: &'static str,
        unit: &str,
        clock: Clock,
        world: rhetsim_kit::security::SecurityWorld,
        trace_sink: Option<Arc<dyn rhetsim_kit::TraceSink>>,
        irq_ports: usize,
    ) -> Box<Self> {
        let mut env = Box::new(Self {
            api: RhHostUnitV1 {
                struct_size: size_of::<RhHostUnitV1>() as u32,
                abi_major: RH_PLUGIN_ABI_MAJOR,
                abi_minor: RH_PLUGIN_ABI_MINOR,
                userdata: std::ptr::null_mut(),
                now_ns: host_now_ns,
                trace_emit: host_trace_emit,
                dma_read: host_dma_read,
                dma_write: host_dma_write,
                irq_set: host_irq_set,
            },
            kind: kind.to_string(),
            unit: unit.to_string(),
            clock,
            world,
            trace_sink,
            state: Mutex::new(HostState {
                mem_bus: None,
                irq_lines: vec![None; irq_ports],
            }),
        });
        env.api.userdata = (&mut *env as *mut HostEnv) as *mut c_void;
        env
    }
}

/// Recover the [`HostEnv`] handed to a plugin callback.
///
/// # Safety
///
/// `userdata` must be the opaque pointer the host passed to the plugin's
/// `create` call and must still be alive (the host owns it for the plugin
/// lifetime).
unsafe fn env_from_raw<'a>(userdata: *mut c_void) -> Option<&'a HostEnv> {
    if userdata.is_null() {
        None
    } else {
        // SAFETY: the caller guarantees `userdata` is the live host-owned
        // `HostEnv` pointer passed to the plugin.
        Some(unsafe { &*(userdata as *const HostEnv) })
    }
}

fn set_error(error: *mut RhErrorV1, code: i32, message: &str) -> i32 {
    if !error.is_null() {
        // SAFETY: the host ABI passes a null or live host-owned error buffer.
        unsafe {
            (*error).set(code, message);
        }
    }
    code
}

unsafe extern "C" fn host_now_ns(userdata: *mut c_void) -> u64 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    unsafe { env_from_raw(userdata) }
        .map(|env| env.clock.now_ns())
        .unwrap_or(0)
}

unsafe extern "C" fn host_trace_emit(userdata: *mut c_void, category: RhStr, message: RhStr) {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return;
    };
    // SAFETY: the host provides valid `RhStr` views for this callback.
    let category = unsafe { category.to_string_lossy() };
    // SAFETY: same valid host-provided string view as `category`.
    let message = unsafe { message.to_string_lossy() };
    if let Some(sink) = &env.trace_sink {
        sink.emit(rhetsim_kit::TraceEvent {
            target: env.kind.clone(),
            unit: Some(env.unit.clone()),
            category,
            message,
        });
    } else {
        tracing::trace!(
            target: "rhetsim.plugin",
            kind = %env.kind,
            category = %category,
            "{message}"
        );
    }
}

unsafe extern "C" fn host_dma_read(
    userdata: *mut c_void,
    addr: u64,
    buf: *mut u8,
    len: usize,
    error: *mut RhErrorV1,
) -> i32 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return set_error(error, RH_ERR_INVALID_ARG, "null host userdata");
    };
    if len > 0 && buf.is_null() {
        return set_error(error, RH_ERR_INVALID_ARG, "null DMA read buffer");
    }
    let Some(bus) = env.state.lock_or_recover().mem_bus.clone() else {
        return set_error(
            error,
            RH_ERR_DMA,
            "DMA is not available (no memory bus bound to this unit)",
        );
    };
    match bus.read_bytes(addr, len, 0, env.world) {
        Ok(bytes) => {
            if len > 0 {
                // SAFETY: `buf` is non-null and writable for `len` bytes per
                // the host callback contract; `bytes` owns its allocation.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, len);
                }
            }
            RH_OK
        }
        Err(failure) => set_error(error, RH_ERR_DMA, &failure.to_string()),
    }
}

unsafe extern "C" fn host_dma_write(
    userdata: *mut c_void,
    addr: u64,
    data: *const u8,
    len: usize,
    error: *mut RhErrorV1,
) -> i32 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return set_error(error, RH_ERR_INVALID_ARG, "null host userdata");
    };
    if len > 0 && data.is_null() {
        return set_error(error, RH_ERR_INVALID_ARG, "null DMA write data");
    }
    let Some(bus) = env.state.lock_or_recover().mem_bus.clone() else {
        return set_error(
            error,
            RH_ERR_DMA,
            "DMA is not available (no memory bus bound to this unit)",
        );
    };
    let bytes = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `data` is non-null and readable for `len` bytes per the
        // host callback contract.
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    match bus.write_bytes(addr, bytes, 0, env.world) {
        Ok(()) => RH_OK,
        Err(failure) => set_error(error, RH_ERR_DMA, &failure.to_string()),
    }
}

unsafe extern "C" fn host_irq_set(
    userdata: *mut c_void,
    line_index: u32,
    level: u32,
    error: *mut RhErrorV1,
) -> i32 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return set_error(error, RH_ERR_INVALID_ARG, "null host userdata");
    };
    let line = {
        let state = env.state.lock_or_recover();
        match state.irq_lines.get(line_index as usize) {
            Some(line) => line.clone(),
            None => {
                return set_error(
                    error,
                    RH_ERR_INVALID_ARG,
                    &format!("IRQ line {line_index} is out of range"),
                );
            }
        }
    };
    let Some(line) = line else {
        // Unconnected lines behave like an unbound IrqOutput handle.
        return RH_OK;
    };
    let result = if level != 0 {
        line.raise()
    } else {
        line.lower()
    };
    match result {
        Ok(()) => RH_OK,
        Err(failure) => set_error(error, RH_ERR_IRQ, &failure.to_string()),
    }
}

struct PluginUnit {
    id: UnitId,
    kind: &'static str,
    handle: *mut c_void,
    ops: UnitOps,
    env: Box<HostEnv>,
    irq_descs: Vec<IrqSourceDesc>,
    caps: UnitCaps,
    _library: Arc<PluginLibrary>,
}

// The ABI requires plugins to declare THREAD_SAFE or HOST_LOCKED; the host
// serializes MMIO through the Unit mutex and host callbacks are synchronized.
// SAFETY: plugin handles are created and used under the Unit mutex; the
// concurrency declaration guarantees plugin-side synchronization.
unsafe impl Send for PluginUnit {}
// SAFETY: see the Send impl above; host callbacks are synchronized.
unsafe impl Sync for PluginUnit {}

impl Drop for PluginUnit {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` was returned by the plugin's `create` callback
            // and is destroyed exactly once here.
            unsafe {
                (self.ops.destroy)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

fn create_plugin_unit(
    ctx: &rhetsim_kit::ComponentBuildCtx<'_>,
    kind: &'static str,
    ops: UnitOps,
    irq_ports: Vec<String>,
    caps: UnitCaps,
    library: Arc<PluginLibrary>,
) -> OmniResult<Box<dyn Unit>> {
    let clock = ctx.clock();
    let irq_descs = irq_descs(&irq_ports);
    let env = HostEnv::new(
        kind,
        ctx.id.as_str(),
        clock,
        ctx.world,
        ctx.trace_sink.clone(),
        irq_descs.len(),
    );
    let config_json = if ctx.config.is_null() {
        "{}".to_string()
    } else {
        serde_json::to_string(ctx.config)
            .map_err(|error| OmniError::InvalidConfig(format!("serialize config: {error}")))?
    };
    let id_text = ctx.id.as_str().to_string();
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    // SAFETY: the ABI table and `env` stay alive for the call; `id_text` and
    // `config_json` are valid for the duration and `error` is a local buffer.
    let handle = unsafe {
        (ops.create)(
            RhStr::from_str(&id_text),
            RhStr::from_str(&config_json),
            &env.api,
            &mut error,
        )
    };
    let code = if error.code != 0 { error.code } else { RH_OK };
    if handle.is_null() || code != RH_OK {
        let message = take_error(&error, "plugin create returned null");
        let message = if code == RH_ERR_PANIC {
            format!("plugin panicked: {message}")
        } else {
            message
        };
        return Err(if code == RH_ERR_INVALID_CONFIG {
            OmniError::InvalidConfig(format!(
                "unit '{}' (plugin kind '{kind}'): {message}",
                ctx.id
            ))
        } else {
            OmniError::RealizeFailed(format!(
                "unit '{}' (plugin kind '{kind}') create failed: {message}",
                ctx.id
            ))
        });
    }
    Ok(Box::new(PluginUnit {
        id: ctx.id.clone(),
        kind,
        handle,
        ops,
        env,
        irq_descs,
        caps,
        _library: library,
    }))
}

fn map_plugin_status(code: i32, message: String, offset: Option<u64>) -> OmniError {
    match code {
        RH_ERR_NOT_SUPPORTED => OmniError::NotSupported("plugin operation"),
        RH_ERR_INVALID_CONFIG => OmniError::InvalidConfig(message),
        RH_ERR_INVALID_ARG => OmniError::InvalidConfig(message),
        RH_ERR_ADDRESS => OmniError::AddressNotMapped(offset.unwrap_or(0)),
        RH_ERR_IRQ => OmniError::IrqNotFound(message),
        RH_ERR_BUSY => OmniError::Busy(message),
        RH_ERR_INVALID_STATE => OmniError::InvalidState(message),
        RH_ERR_PANIC => OmniError::Internal(format!("plugin panicked: {message}")),
        _ => OmniError::Internal(format!("plugin error {code}: {message}")),
    }
}

fn call_plugin_status(
    context: &str,
    offset: Option<u64>,
    call: impl FnOnce(*mut RhErrorV1) -> i32,
) -> OmniResult<()> {
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    let status = call(&mut error);
    let code = if error.code != 0 { error.code } else { status };
    if code == RH_OK {
        Ok(())
    } else {
        let message = format!(
            "{context}: {}",
            take_error(&error, &format!("plugin error code {code}"))
        );
        Err(map_plugin_status(code, message, offset))
    }
}

impl Unit for PluginUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn caps(&self) -> UnitCaps {
        self.caps
    }

    fn realize(&mut self, ctx: &mut RealizeCtx<'_>) -> OmniResult<()> {
        {
            let mut state = self.env.state.lock_or_recover();
            state.mem_bus = ctx.mem_bus.clone();
            state.irq_lines = self
                .irq_descs
                .iter()
                .map(|desc| ctx.irq_router.get_line(&self.id, &desc.name).ok())
                .collect();
        }
        if let Some(realize) = self.ops.realize {
            let handle = self.handle;
            call_plugin_status(&format!("unit '{}' realize", self.id), None, |error| {
                // SAFETY: `handle` is the live plugin unit handle and `error`
                // is a local host error buffer.
                unsafe { realize(handle, error) }
            })?;
        }
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        if let Some(reset) = self.ops.reset {
            let handle = self.handle;
            call_plugin_status(&format!("unit '{}' reset", self.id), None, |error| {
                // SAFETY: `handle` is the live plugin unit handle and `error`
                // is a local host error buffer.
                unsafe { reset(handle, error) }
            })?;
        }
        Ok(())
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        self.caps
            .contains(UnitCaps::ADDRESSABLE)
            .then_some(self as &dyn MemTarget)
    }

    fn irq_source_descs(&self) -> &[IrqSourceDesc] {
        &self.irq_descs
    }
}

impl MemTarget for PluginUnit {
    fn target_id(&self) -> u32 {
        0x504c_5547
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        match self.ops.mmio_size {
            // SAFETY: `self.handle` is the live plugin unit handle.
            Some(size) => unsafe { size(self.handle) },
            None => 0,
        }
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let Some(read) = self.ops.mmio_read else {
            return Err(OmniError::NotSupported("plugin MMIO read"));
        };
        let width = access_bytes(size)?;
        let handle = self.handle;
        let mut value = 0u64;
        call_plugin_status(
            &format!("unit '{}' MMIO read 0x{offset:x}", self.id),
            Some(offset),
            |error| {
                // SAFETY: `handle` is live and `value`/`error` are local
                // writable buffers.
                unsafe { read(handle, offset, width, &mut value, error) }
            },
        )?;
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        let Some(write) = self.ops.mmio_write else {
            return Err(OmniError::NotSupported("plugin MMIO write"));
        };
        let width = access_bytes(size)?;
        let handle = self.handle;
        call_plugin_status(
            &format!("unit '{}' MMIO write 0x{offset:x}", self.id),
            Some(offset),
            |error| {
                // SAFETY: `handle` is live and `error` is a local writable
                // buffer.
                unsafe { write(handle, offset, width, value, error) }
            },
        )
    }
}

fn access_bytes(size: MemAccessSize) -> OmniResult<u32> {
    match size {
        MemAccessSize::U8 => Ok(1),
        MemAccessSize::U16 => Ok(2),
        MemAccessSize::U32 => Ok(4),
        MemAccessSize::U64 => Ok(8),
        MemAccessSize::U128 => Err(OmniError::InvalidAccessSize(16)),
    }
}
