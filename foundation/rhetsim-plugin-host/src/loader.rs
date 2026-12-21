//! Plugin loading, validation, and loaded class catalog integration.

use super::class::{convert_class, read_class_desc};
use super::error::{
    catch_panic, invalid, take_error, validate_headers, validate_str_view, PluginError,
    PluginResult,
};
use super::host::host_log;
use super::library::PluginLibrary;
use rhetsim_kit::class::ComponentClass;
use rhetsim_plugin_abi::*;
use std::collections::BTreeSet;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_PLUGIN_CLASSES: u32 = 256;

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
    let plugin_ptr = match catch_panic(|| unsafe { entry(&host_api, &mut error) }) {
        Ok(pointer) => pointer,
        Err(payload) => {
            error.set(RH_ERR_PANIC, &payload);
            std::ptr::null()
        }
    };
    if plugin_ptr.is_null() {
        let code = if error.code == 0 {
            RH_ERR_INTERNAL
        } else {
            error.code
        };
        let message = take_error(&error, &bytes, "plugin entry returned null");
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
    parse_semver(&version).map_err(|reason| {
        invalid(
            &display,
            format!("plugin version '{version}' is not valid SemVer: {reason}"),
        )
    })?;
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
    if stride > RH_MAX_CLASS_DESC_BYTES {
        return Err(invalid(
            &display,
            format!(
                "plugin class descriptor stride {stride} exceeds limit {RH_MAX_CLASS_DESC_BYTES}"
            ),
        ));
    }
    let table_bytes = class_count
        .checked_mul(stride)
        .ok_or_else(|| invalid(&display, "plugin class table size overflow"))?;
    if table_bytes > isize::MAX as usize {
        return Err(invalid(
            &display,
            format!("plugin class table size {table_bytes} exceeds addressable memory"),
        ));
    }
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
