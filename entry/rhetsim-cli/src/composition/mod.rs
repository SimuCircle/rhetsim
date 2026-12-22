//! Composition root: catalog registration and platform building.
pub mod catalog;
pub mod plugins;

/// Clear process-scoped startup plugins/IPs and extra classes for repeated runs.
pub(crate) fn reset_process_state() {
    plugins::reset_process_state();
    catalog::reset_extra_classes();
}
