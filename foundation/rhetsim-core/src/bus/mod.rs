//! Bus 层
//!
//! Runtime-wired buses: `mem_bus`, `irq_bus`, `sync_bus` and
//! `timing_coordinator`. `data_bus`, `reset_bus`, `power_bus` and
//! `interconnect_bus` are experimental/unimplemented declaration contracts:
//! they are not wired into the Realizer runtime yet and must not be presented
//! as delivered data paths.

pub mod data_bus;
pub mod interconnect_bus;
pub mod irq_bus;
pub mod mem_bus;
pub mod power_bus;
pub mod reset_bus;
pub mod sync_bus;
pub mod timing_coordinator;
