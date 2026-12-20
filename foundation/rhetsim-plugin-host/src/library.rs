//! Dynamic plugin library loading and unloading.

use super::error::{PluginError, PluginResult};
use std::ffi::{c_void, CString};
use std::path::{Path, PathBuf};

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
    pub(super) fn open(path: &Path) -> PluginResult<Self> {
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
    pub(super) fn open(path: &Path) -> PluginResult<Self> {
        Err(PluginError::Open {
            path: path.display().to_string(),
            message: "dynamic plugins require a unix platform".to_string(),
        })
    }

    #[cfg(unix)]
    pub(super) fn symbol(&self, name: &str) -> Option<*mut c_void> {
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
    pub(super) fn symbol(&self, _name: &str) -> Option<*mut c_void> {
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
