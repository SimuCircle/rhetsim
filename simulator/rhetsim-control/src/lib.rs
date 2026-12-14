//! Control-plane request, machine-provider, realization and execution contracts.

pub mod execute;
pub mod provider;
pub mod providers;
pub mod request;

pub use provider::{MachineProvider, MachineRegistry};
pub use request::{
    InspectAction, MachineRef, ManifestSource, Overrides, Request, ResolvedSource, X86Overrides,
};
