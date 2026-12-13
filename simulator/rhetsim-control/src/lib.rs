//! Control-plane request and machine-provider contracts.
//!
//! 5A.1 is the skeleton: the request/provider types live here, while the CLI
//! wiring and machine providers land in 5A.2.

pub mod execute;
pub mod provider;
pub mod providers;
pub mod request;

pub use provider::{MachineKind, MachineProvider, MachineRegistry};
pub use request::{
    InspectAction, MachineRef, ManifestSource, Overrides, Request, X86Overrides,
};
