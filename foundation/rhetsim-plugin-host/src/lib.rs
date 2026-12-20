//! Host loader for RhetSim dynamic component plugins (ABI v1).
//!
//! The loader opens a `cdylib` with `dlopen`, calls its
//! [`rh_plugin_entry_v1`](rhetsim_plugin_abi::RH_PLUGIN_ENTRY_SYMBOL) entry,
//! validates the exported class metadata and converts each class into the
//! same [`ComponentClass`] used by built-in components
//! (`ComponentSource::External`). Unit handles are wrapped in a host `Unit`
//! implementation that bridges MMIO, IRQ, DMA, clock, trace and config
//! validation callbacks.

mod class;
mod error;
mod host;
mod library;
mod loader;
mod unit;

pub use error::{PluginError, PluginResult};
pub use library::PluginLibrary;
pub use loader::{load_plugin, LoadedPlugin};
