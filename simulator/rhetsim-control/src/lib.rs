//! Control plane: requests, machine providers, realization/execution and the
//! command-driven [`Session`].

pub mod command;
pub mod execute;
pub mod provider;
pub mod providers;
pub mod request;
pub mod session;

pub use command::{Audience, CommandClass, CommandError, CommandRegistry, RequestId, TypedCommand};
pub use execute::{BuiltPlatform, ExecuteError, ExecuteReport, RunOptions, SchedulerRuntime};
pub use provider::{MachineProvider, MachineRegistry};
pub use request::{
    InspectAction, MachineRef, ManifestSource, Overrides, Request, ResolvedSource, X86Overrides,
};
pub use session::{CommandOutcome, Session, SessionEvent, SessionRuntime, SessionState};
