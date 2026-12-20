//! Plugin loader error types and ABI error/validation helpers.

use rhetsim_plugin_abi::{RhErrorV1, RhStr};
use std::path::Path;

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

pub(super) fn invalid(path: &str, message: impl Into<String>) -> PluginError {
    PluginError::Invalid {
        path: path.to_string(),
        message: message.into(),
    }
}

pub(super) fn validate_str_view(raw: RhStr, field: &str, display: &str) -> PluginResult<()> {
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

pub(super) fn take_error(error: &RhErrorV1, fallback: &str) -> String {
    // SAFETY: `error` is the owned error out-buffer filled by the failed
    // plugin call immediately before this read.
    unsafe { error.message() }
        .filter(|message| !message.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}
