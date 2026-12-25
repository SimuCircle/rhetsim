//! Interactive stdio control monitor for generic manifest sessions.
//!
//! The guest UART and the control monitor share stdin. Guest output is drained
//! from the UART each tick; `Ctrl-A c` switches the input between the guest
//! console and the monitor, and `Ctrl-A x` shuts the session down. Commands are
//! queued by the reader thread and applied by [`rhetsim_control::Session::tick`] at a step
//! boundary.

mod console;
mod input;
mod markers;
mod metadata;
mod output;
mod qmp;
mod runner;

/// Longest scheduler budget between two input polls.
pub const MONITOR_QUANTUM_NS: u64 = 1_000_000;

pub use console::find_console;
pub use markers::MarkerScanner;
pub use metadata::{
    manifest_digest, prepare_ip_session, record_preloaded_ips, record_start_and_topology,
};
pub use rhetsim_control::evidence::checker_mode_name;
pub use rhetsim_control::manifest_overrides::expanded_manifest_digest;
// Keep the original crate-visible monitor path for event helpers.
#[allow(unused_imports)]
pub(crate) use output::{dispatch_events, event_json};
pub(crate) use runner::{run, MonitorRequest};
