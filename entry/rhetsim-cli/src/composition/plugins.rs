//! Process-level dynamic plugin and IP package loading for the CLI
//! composition root.
//!
//! `--plugin <path>` loads raw dynamic libraries and `--ip <name[@version]>`
//! loads conformance-gated packages from the local IP library. Both are
//! parsed once per process before commands run; the loaded libraries/classes
//! live in a process-wide set so every catalog built by the command (inspect,
//! validate, list-units, run/realize) sees the same external classes.
//! Session-scoped `ip load/unload` lives in `rhetsim_ip::IpSession`; canonic
//! startup-loaded IPs are shared by `Arc` so their metadata is preserved.

use crate::cli::args::ParsedArgs;
use crate::cli::{runtime_error, CliError};
use rhetsim_ip::{IpLibrary, IpSession, LoadedIp};
use rhetsim_kit::ComponentCatalog;
use rhetsim_plugin_host::{load_plugin, LoadedPlugin};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

struct ProcessIps {
    plugins: Vec<LoadedPlugin>,
    ips: Vec<Arc<LoadedIp>>,
}

static STATE: OnceLock<ProcessIps> = OnceLock::new();

/// Load all `--plugin <path>` and `--ip <spec>` arguments into the
/// process-level set.
pub(crate) fn init_from_args(parsed: &ParsedArgs) -> Result<(), CliError> {
    let paths = parsed.str_all("--plugin");
    let ip_specs = parsed.str_all("--ip");
    if paths.is_empty() && ip_specs.is_empty() {
        return Ok(());
    }
    let mut plugins = Vec::with_capacity(paths.len());
    for path in paths {
        let plugin = load_plugin(&path).map_err(|error| runtime_error(error.to_string()))?;
        plugins.push(plugin);
    }
    let mut ips = Vec::with_capacity(ip_specs.len());
    if !ip_specs.is_empty() {
        let library =
            IpLibrary::open_default().map_err(|error| runtime_error(error.to_string()))?;
        for spec in ip_specs {
            let loaded = library
                .load(&spec)
                .map_err(|error| runtime_error(error.to_string()))?;
            ips.push(Arc::new(loaded));
        }
    }
    if STATE.set(ProcessIps { plugins, ips }).is_err() {
        return Err(runtime_error(
            "dynamic plugins were already initialized in this process",
        ));
    }
    Ok(())
}

/// Insert `--plugin <path>` classes into `catalog`.
pub(crate) fn insert_base_into(catalog: &mut ComponentCatalog) -> Result<(), String> {
    let Some(state) = STATE.get() else {
        return Ok(());
    };
    for plugin in &state.plugins {
        plugin
            .insert_into(catalog)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Insert `--ip <spec>` classes into `catalog`.
pub(crate) fn insert_ip_into(catalog: &mut ComponentCatalog) -> Result<(), String> {
    let Some(state) = STATE.get() else {
        return Ok(());
    };
    for loaded in &state.ips {
        loaded
            .plugin
            .insert_into(catalog)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Build a session IP registry with the startup-preloaded packages and the
/// current live unit-kind counts.
pub(crate) fn build_ip_session(
    live_kinds: BTreeMap<String, usize>,
    reserved_kinds: BTreeSet<String>,
) -> Result<IpSession, String> {
    let library = IpLibrary::open_default().map_err(|error| error.to_string())?;
    let preloaded = STATE
        .get()
        .map(|state| state.ips.clone())
        .unwrap_or_default();
    Ok(IpSession::new(
        library,
        preloaded,
        live_kinds,
        reserved_kinds,
    ))
}

/// Verify scenario-required external IP packages were startup-loaded.
///
/// v1 resolves scenario `ips = ["name@version"]` references only through
/// `--ip name@version`; a missing version fails before manifest realization
/// instead of silently falling back to another version.
pub(crate) fn verify_required_ips(required: &[String]) -> Result<(), String> {
    if required.is_empty() {
        return Ok(());
    }
    let loaded = STATE
        .get()
        .map(|state| {
            state
                .ips
                .iter()
                .map(|loaded| loaded.record.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut missing = Vec::new();
    for spec in required {
        let Some((name, version)) = spec.split_once('@') else {
            return Err(format!(
                "scenario IP reference '{spec}' must have the form name@version"
            ));
        };
        if !loaded
            .iter()
            .any(|record| record.name == name && record.version == version)
        {
            missing.push(spec.clone());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let loaded_versions: Vec<String> = loaded
        .iter()
        .map(|record| format!("{}@{}", record.name, record.version))
        .collect();
    Err(format!(
        "scenario requires IP package(s) not loaded: {}; pass --ip <name@version> for each (startup loaded: {})",
        missing.join(", "),
        if loaded_versions.is_empty() {
            "none".to_string()
        } else {
            loaded_versions.join(", ")
        }
    ))
}

/// Names of loaded plugins/IPs (for diagnostics/tests).
#[allow(dead_code)]
pub(crate) fn loaded_plugin_names() -> Vec<String> {
    let Some(state) = STATE.get() else {
        return Vec::new();
    };
    let mut names: Vec<String> = state
        .plugins
        .iter()
        .map(|plugin| plugin.name.clone())
        .collect();
    names.extend(state.ips.iter().map(|loaded| loaded.record.name.clone()));
    names
}
