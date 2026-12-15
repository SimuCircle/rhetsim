//! Control plane: requests, machine providers, realization/execution and the
//! command-driven [`Session`].

pub mod checker;
pub mod command;
pub mod evidence;
pub mod execute;
mod ip_commands;
pub mod metrics;
pub mod provider;
pub mod providers;
pub mod replay;
pub mod request;
pub mod run_dir;
pub mod scenario;
pub mod session;

pub use checker::CheckerBundle;
pub use command::{Audience, CommandClass, CommandError, CommandRegistry, RequestId, TypedCommand};
pub use evidence::{
    canonical_json, canonical_sha256, EvidenceMetadata, EVIDENCE_DIGEST_ALG,
    EVIDENCE_SCHEMA_VERSION,
};
pub use execute::{BuiltPlatform, ExecuteError, ExecuteReport, RunOptions, SchedulerRuntime};
pub use metrics::{MetricsBundle, UnitModelInfo};
pub use provider::{MachineProvider, MachineRegistry};
pub use replay::{
    compare as compare_replay, ReplayCommand, ReplayComparison, ReplayDiff, ReplayError,
    ReplayEvent, ReplayEvidence,
};
pub use request::{
    InspectAction, MachineRef, ManifestSource, Overrides, Request, ResolvedSource, X86Overrides,
};
pub use run_dir::RunDir;
pub use scenario::{ScenarioMeta, ScenarioProvider, ScenarioRunDefaults};
pub use session::{
    CommandOutcome, DomainSummary, RuntimeSummary, ScopeSummary, Session, SessionEvent,
    SessionRuntime, SessionState,
};
