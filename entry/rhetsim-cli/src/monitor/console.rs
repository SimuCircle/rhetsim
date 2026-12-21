//! Console discovery, draining and muting helpers.

use rhetsim_core::host::ConsoleIo;
use rhetsim_core::sync::MutexExt;
use rhetsim_realizer::Platform;
use std::io::Write;
use std::sync::Arc;

pub(super) fn mute_console_output(platform: &Platform) {
    for domain in &platform.domains {
        for unit in domain.units.inner().all_units() {
            {
                let mut guard = unit.lock_or_recover();
                if let Some(props) =
                    guard.capability_mut::<rhetsim_core::unit::UnitPropertiesCapability>()
                {
                    let _ = props.set_property("console", "off");
                }
            }
        }
    }
}

pub fn find_console(
    platform: &Platform,
    catalog: Option<&rhetsim_kit::ComponentCatalog>,
) -> Option<Arc<dyn ConsoleIo>> {
    rhetsim_control::discover_platform_console(platform, catalog)
}

pub(super) fn drain_console(
    console: Option<&Arc<dyn ConsoleIo>>,
    log: &mut Option<std::fs::File>,
    emit_stdout: bool,
) -> Vec<u8> {
    let Some(console) = console else {
        return Vec::new();
    };
    let bytes = console.take_output();
    if bytes.is_empty() {
        return bytes;
    }
    if let Some(log) = log.as_mut() {
        let _ = log.write_all(&bytes);
        let _ = log.flush();
    }
    if emit_stdout {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(&bytes);
        let _ = stdout.flush();
    }
    bytes
}
