//! CPU runtime state, memory, interrupt wiring and platform contracts.

pub mod debug;
pub mod irq;
pub mod memory;
pub mod metrics;
pub mod ops;
pub mod snapshot;
pub mod state;
pub mod timer;
pub mod unit;

pub use state::ArmCpu;
