//! Plugin loader error types and ABI error/validation helpers.

use rhetsim_plugin_abi::{RhErrorV1, RhStr, RH_MAX_TEXT_BYTES};
use std::path::Path;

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

pub(super) fn invalid(path: &str, message: impl Into<String>) -> PluginError {
    PluginError::Invalid {
        path: path.to_string(),
        message: message.into(),
    }
}

pub(super) fn validate_str_view(raw: RhStr, field: &str, display: &str) -> PluginResult<()> {
    if raw.len > RH_MAX_TEXT_BYTES {
        return Err(invalid(
            display,
            format!(
                "{field} length {} exceeds the {RH_MAX_TEXT_BYTES} byte limit",
                raw.len
            ),
        ));
    }
    if raw.len > 0 && raw.data.is_null() {
        return Err(invalid(display, format!("{field} has a null data pointer")));
    }
    Ok(())
}

pub(super) fn validate_headers(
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

/// Copy a plugin-written error message, trusting only the host-owned buffer
/// that was passed to the call.
pub(super) fn take_error(error: &RhErrorV1, buffer: &[u8], fallback: &str) -> String {
    if error.message.is_null()
        || error.message as *const u8 != buffer.as_ptr()
        || error.message_capacity > buffer.len()
    {
        return fallback.to_string();
    }
    let len = error
        .message_length
        .min(error.message_capacity)
        .min(buffer.len());
    if len == 0 {
        return fallback.to_string();
    }
    // SAFETY: the pointer matches the host-owned buffer and `len` is clamped
    // to its capacity, so the read stays within the initialized buffer.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr(), len) };
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    if text.is_empty() {
        fallback.to_string()
    } else {
        text
    }
}

pub(super) fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic in plugin call".to_string()
    }
}

/// Run one host-to-plugin call under `catch_unwind` so an escaping plugin
/// panic becomes a normal error instead of unwinding through the host.
pub(super) fn catch_panic<T>(call: impl FnOnce() -> T) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
        Ok(value) => Ok(value),
        Err(payload) => Err(panic_message(payload)),
    }
}
