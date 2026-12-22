//! Process-level dynamic plugin and IP loading for the CLI composition root.
//!
//! Startup `--plugin` registrations are process-lifetime; startup `--ip`
//! packages transfer strong ownership to the first `IpSession` while the
//! composition root keeps weak references, so `ip unload` releases the library.
//! Call [`super::reset_process_state`] between independent in-process runs.

use crate::cli::args::ParsedArgs;
use crate::cli::{runtime_error, CliError};
use rhetsim_core::sync::MutexExt;
use rhetsim_ip::{IpLibrary, IpSession, LoadedIp};
use rhetsim_kit::ComponentCatalog;
use rhetsim_plugin_host::{load_plugin, LoadedPlugin};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, Weak};

struct ProcessIps {
    plugins: Vec<Arc<LoadedPlugin>>,
    startup_ips: Vec<Arc<LoadedIp>>,
    ip_refs: Vec<Weak<LoadedIp>>,
}

static STATE: Mutex<Option<ProcessIps>> = Mutex::new(None);

/// Load all `--plugin <path>` and `--ip <spec>` arguments into the
/// process-level set.
pub fn init_from_args(parsed: &ParsedArgs) -> Result<(), CliError> {
    let paths = parsed.str_all("--plugin");
    let ip_specs = parsed.str_all("--ip");
    if paths.is_empty() && ip_specs.is_empty() {
        return Ok(());
    }
    let mut plugins = Vec::with_capacity(paths.len());
    for path in paths {
        let plugin = load_plugin(&path).map_err(|error| runtime_error(error.to_string()))?;
        plugins.push(Arc::new(plugin));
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
    let mut guard = STATE.lock_or_recover();
    if guard.is_some() {
        return Err(runtime_error(
            "composition state already initialized; reset it before reinitializing",
        ));
    }
    *guard = Some(ProcessIps {
        plugins,
        startup_ips: ips,
        ip_refs: Vec::new(),
    });
    Ok(())
}

fn current_ips() -> Vec<Arc<LoadedIp>> {
    let guard = STATE.lock_or_recover();
    let Some(state) = guard.as_ref() else {
        return Vec::new();
    };
    if !state.startup_ips.is_empty() {
        state.startup_ips.clone()
    } else {
        state.ip_refs.iter().filter_map(Weak::upgrade).collect()
    }
}

/// Insert `--plugin <path>` classes into `catalog`.
pub(crate) fn insert_base_into(catalog: &mut ComponentCatalog) -> Result<(), String> {
    let guard = STATE.lock_or_recover();
    let Some(state) = guard.as_ref() else {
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
    for loaded in current_ips() {
        loaded
            .plugin
            .insert_into(catalog)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Build a session IP registry; the first session takes the strong owners.
pub(crate) fn build_ip_session(reserved_kinds: BTreeSet<String>) -> Result<IpSession, String> {
    let library = IpLibrary::open_default().map_err(|error| error.to_string())?;
    let preloaded = {
        let mut guard = STATE.lock_or_recover();
        match guard.as_mut() {
            Some(state) if !state.startup_ips.is_empty() => {
                let strong = std::mem::take(&mut state.startup_ips);
                state.ip_refs = strong.iter().map(Arc::downgrade).collect();
                strong
            }
            Some(state) => state.ip_refs.iter().filter_map(Weak::upgrade).collect(),
            None => Vec::new(),
        }
    };
    Ok(IpSession::new(library, preloaded, reserved_kinds))
}

/// Verify scenario-required external IP packages were startup-loaded.
///
/// v1 resolves scenario `ips = ["name@version"]` references only through
/// `--ip name@version`; a missing version fails before manifest realization
/// instead of silently falling back to another version.
pub fn verify_required_ips(required: &[String]) -> Result<(), String> {
    if required.is_empty() {
        return Ok(());
    }
    let loaded: Vec<_> = current_ips()
        .iter()
        .map(|loaded| loaded.record.clone())
        .collect();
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

/// Drop process-level plugin/IP state (embedded frontends/tests).
pub(crate) fn reset_process_state() {
    *STATE.lock_or_recover() = None;
}
