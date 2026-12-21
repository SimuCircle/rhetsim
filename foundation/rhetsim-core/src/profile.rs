//! Component-owned profile hooks and composed profile reports.
//!
//! A component model that wants a boot summary, workload stop counter or
//! performance report implements [`ProfileHook`] and exposes it through
//! `ProfileHookCapability`. The entry profile layer discovers hooks generically;
//! concrete device/model formatting stays in the component.
//!
//! Reports that combine several devices (for example an accelerator pipeline)
//! implement [`ProfileComposer`] and receive the participating stage snapshots
//! through [`CompositeReportRequest`].

use std::any::Any;
use std::path::Path;

/// A profile summary/report hook exposed by a component unit.
pub trait ProfileHook: Send + Sync {
    /// Stable key matching profile data and CLI report flags (`kpu`, `ai2d`).
    fn profile_key(&self) -> &'static str;

    /// Short display label used in boot banners and diagnostic messages.
    fn profile_label(&self) -> &'static str;

    /// Active model name (`functional`, `performance`, ...).
    fn model_name(&self) -> &'static str;

    /// Completed job count used by workload stop hooks.
    fn jobs(&self) -> u64;

    /// Component-owned summary fields for the boot log, without the profile
    /// prefix (for example `model=performance jobs=3 ...`).
    fn summary(&self) -> String;

    /// Whether the active model can produce a performance report.
    fn supports_report(&self) -> bool;

    /// Write the component's deterministic report files into `request.dir`.
    fn write_report(&self, request: &ProfileReportRequest<'_>) -> Result<(), String>;

    /// Detached snapshot for profile-level composed reports.
    fn report_snapshot(&self) -> Option<Box<dyn Any + Send + Sync>>;
}

/// Inputs passed to [`ProfileHook::write_report`].
pub struct ProfileReportRequest<'a> {
    /// Destination directory for the report files.
    pub dir: &'a Path,
    /// Workload label recorded in the report.
    pub label: &'a str,
    /// Unit manifest configuration encoded as JSON.
    pub config_json: &'a str,
}

/// One participating device stage in a composed profile report.
pub struct CompositeStage {
    /// The contributing component's profile key.
    pub key: &'static str,
    /// Unit manifest configuration encoded as JSON.
    pub config_json: String,
    /// Detached snapshot produced by [`ProfileHook::report_snapshot`].
    pub snapshot: Option<Box<dyn Any + Send + Sync>>,
}

/// Inputs passed to [`ProfileComposer::write_report`].
pub struct CompositeReportRequest<'a> {
    /// Destination directory for the composed report files.
    pub dir: &'a Path,
    /// Workload label recorded in the report.
    pub label: &'a str,
    /// Profile name used in failure log messages.
    pub profile_name: &'a str,
    /// Inferences/frames covered by the run.
    pub frames: u64,
    /// Participating component stages in discovery order.
    pub stages: &'a [CompositeStage],
}

/// A profile-level report composed from multiple component hooks.
pub trait ProfileComposer: Send + Sync {
    /// Stable key matching profile data and CLI report flags.
    fn profile_key(&self) -> &'static str;

    /// Write the composed report and return its summary fields for the boot log.
    fn write_report(&self, request: &CompositeReportRequest<'_>) -> Result<String, String>;
}
