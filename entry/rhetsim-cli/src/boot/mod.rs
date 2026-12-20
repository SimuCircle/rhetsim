//! Boot orchestration: configuration preflight, console, platform hooks.

pub(crate) mod console;
pub mod hotplug;
pub(crate) mod plan;
pub mod platform;
pub(crate) mod power;
