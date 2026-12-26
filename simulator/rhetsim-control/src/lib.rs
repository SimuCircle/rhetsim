//! Control plane: requests, machine providers, realization/execution and the
//! command-driven [`Session`].

pub mod boundary_report;
pub mod builtin_presets;
pub mod checker;
pub mod command;
pub mod cross_model;
pub mod evidence;
pub mod execute;
pub mod free_running;
mod ip_commands;
pub mod machine_provider;
pub mod manifest_overrides;
pub mod metrics;
pub mod platform_boot;
pub mod qos_timing;
pub mod replay;
pub mod request;
pub mod run_dir;
pub mod scenario;
pub mod session;
mod slot_commands;
pub mod stdin_raw;
pub mod timebase;

pub use checker::{
    cross_model_summary, cross_model_violations, CheckerBundle, CrossModelChecker,
    CrossModelSummary,
};
pub use command::{Audience, CommandClass, CommandError, CommandRegistry, RequestId, TypedCommand};
pub use cross_model::{
    built_mem_violations, built_metrics_bundle, collect_cross_model_observations,
    write_cross_model_evidence, CanonicalEventRecorder, CrossModelPassEvidence, FanoutTraceSink,
};
pub use evidence::{
    canonical_json, canonical_sha256, checker_mode_name, EvidenceMetadata, EVIDENCE_DIGEST_ALG,
    EVIDENCE_SCHEMA_VERSION,
};
pub use execute::{
    BuiltPlatform, ExecuteError, ExecuteReport, PlatformHooks, RunOptions, RuntimeContext,
    SchedulerRuntime,
};
pub use free_running::{
    build_domain_lifecycle, build_free_running_scope, collect_platform_exit_sinks,
    default_free_running_tuning, discover_console, discover_console_writer,
    discover_platform_console, discover_shutdown_sinks, free_running_platform,
    prepare_root_platform, BootContextProvider, FreeRunningPlatformGroup, FreeRunningSpec,
    FREE_RUNNING_IDLE_BATCH_JUMP, FREE_RUNNING_IDLE_BATCH_ROUNDS, FREE_RUNNING_IDLE_HORIZON_TICKS,
    FREE_RUNNING_IDLE_SLICE_TICKS, FREE_RUNNING_TIMEBASE_HZ,
};
pub use machine_provider::{MachineProvider, MachineRegistry};
pub use manifest_overrides::{apply_boot_overrides, expanded_manifest_digest, BootOverrides};
pub use metrics::{MetricsBundle, UnitModelInfo};
pub use platform_boot::{
    apply_jit_controls, initialize_scope_power, sync_domain_scope, PlatformBootBackend,
    PlatformBootOps,
};
pub use qos_timing::{
    drain_qos_completions, record_qos_completion, BoundarySyncPoller, FabricQosClock,
    SerializedTimingPoller,
};
pub use replay::{
    compare as compare_replay, ReplayCommand, ReplayComparison, ReplayDiff, ReplayError,
    ReplayEvent, ReplayEvidence,
};
pub use request::{
    InspectAction, MachineRef, ManifestSource, Overrides, Request, ResolvedSource, X86Overrides,
};
pub use rhetsim_core::error::{OrchestrationError, OrchestrationResult};
pub use rhetsim_hotplug::{
    HotplugSnapshot, SlotAction, SlotAttention, SlotBdf, SlotCompletion, SlotLifecycle,
    SlotOutcome, SlotPowerState, SlotPresence, SlotRequest, SlotSnapshot, SlotSpec, SlotSubmit,
    SlotTemplateSpec, SlotWindow,
};
pub use run_dir::RunDir;
pub use scenario::{ScenarioMeta, ScenarioProvider, ScenarioRunDefaults};
pub use session::{
    CommandOutcome, DomainSummary, RuntimeSummary, ScopeSummary, Session, SessionEvent,
    SessionRuntime, SessionState,
};
