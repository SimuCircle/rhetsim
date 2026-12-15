//! Process-level dynamic plugin loading for the CLI composition root.
//!
//! `--plugin <path>` is parsed once per process before commands run. The
//! loaded libraries/classes live in a process-wide set so every catalog built
//! by the command (inspect, validate, list-units, run/realize) sees the same
//! external classes. Classes keep their `Arc<PluginLibrary>` alive directly;
//! the global set additionally keeps the loaded metadata for the process
//! lifetime (A7.1 has no runtime unload command).

use crate::cli::args::ParsedArgs;
use crate::cli::{runtime_error, CliError};
use rhetsim_component::ComponentCatalog;
use rhetsim_plugin_host::{load_plugin, LoadedPlugin};
use std::sync::OnceLock;

static PLUGINS: OnceLock<Vec<LoadedPlugin>> = OnceLock::new();

/// Load all `--plugin <path>` arguments (if any) into the process-level set.
pub(crate) fn init_from_args(parsed: &ParsedArgs) -> Result<(), CliError> {
    let paths = parsed.str_all("--plugin");
    if paths.is_empty() {
        return Ok(());
    }
    let mut plugins = Vec::with_capacity(paths.len());
    for path in paths {
        let plugin = load_plugin(&path).map_err(|error| runtime_error(error.to_string()))?;
        plugins.push(plugin);
    }
    if PLUGINS.set(plugins).is_err() {
        return Err(runtime_error(
            "dynamic plugins were already initialized in this process",
        ));
    }
    Ok(())
}

/// Insert all loaded plugin classes into `catalog`.
pub(crate) fn insert_into(catalog: &mut ComponentCatalog) -> Result<(), String> {
    let Some(plugins) = PLUGINS.get() else {
        return Ok(());
    };
    for plugin in plugins {
        plugin
            .insert_into(catalog)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Names of loaded plugins (for diagnostics/tests).
#[allow(dead_code)]
pub(crate) fn loaded_plugin_names() -> Vec<String> {
    PLUGINS
        .get()
        .map(|plugins| plugins.iter().map(|plugin| plugin.name.clone()).collect())
        .unwrap_or_default()
}
