//! QMP compatibility wire types.
//!
//! The local unix-socket QMP frontend lives in
//! `entry/rhetsim-cli/src/qmp_monitor.rs` and maps requests/events onto the
//! shared control-plane Session. This crate only owns the QMP message types
//! exchanged by that frontend.

pub mod qmp;
