//! Declarative machine-profile policy.
//!
//! All machine differences are data from the manifest's [`ProfileDesc`]:
//! console defaults, completion markers and report labels. This module only
//! interprets that data with generic boot hooks; there is no per-machine
//! handler registry. Device summaries and reports come from component
//! [`ProfileHook`] implementations, and composed reports from
//! [`ProfileComposer`] implementations.

use crate::cli::args::ParsedArgs;
use rhetsim_core::profile::{
    CompositeReportRequest, CompositeStage, ProfileHook, ProfileReportRequest,
};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::Unit;
use rhetsim_manifest::ProfileDesc;
use serde_json::Value;
use std::any::Any;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, info};

const DEFAULT_INIT_MARKER: &[u8] = b"as init process";
const DEFAULT_AI_DONE_MARKER: &[u8] = b"AI_DONE";

/// Resolved profile data plus generic hooks.
#[derive(Clone, Debug, Default)]
pub(crate) struct Profile {
    data: Option<ProfileDesc>,
}

impl Profile {
    /// Stable profile name for logs and labels.
    pub(crate) fn name(&self) -> String {
        self.data
            .as_ref()
            .map(|profile| profile.name.clone())
            .unwrap_or_else(|| "generic".to_string())
    }

    /// Unit id used when `--aux-uart-log` is passed without `--aux-uart`.
    pub(crate) fn aux_uart_id(&self) -> Option<&str> {
        self.data
            .as_ref()
            .and_then(|profile| profile.console.aux_uart.as_deref())
    }

    /// Per-boot hooks implementing config-driven stop conditions and reports.
    pub(crate) fn hooks(&self, parsed: &ParsedArgs) -> Result<Box<dyn BootHooks>, String> {
        Ok(Box::new(ConfiguredHooks::new(self.data.as_ref(), parsed)?))
    }
}

/// Per-boot platform hooks.
pub(crate) trait BootHooks {
    /// Reset per-boot state before a (re)boot starts.
    fn begin_boot(&mut self) {}

    /// Media frame limit that device models should stop at, if any.
    fn frame_limit(&self) -> Option<u64> {
        None
    }

    /// Called before each CPU batch, after device time has advanced.
    fn before_exec(&mut self, _ctx: &mut BeforeExec<'_>) -> Option<Stop> {
        None
    }

    /// Called after the auxiliary console was drained.
    fn after_uart(&mut self, _ctx: &mut AfterUart<'_>) -> Option<Stop> {
        None
    }

    /// End-of-run summaries and report files.
    fn finish(&mut self, _ctx: &Finish<'_>) {}

    /// Success without the Linux init marker, with the reason to log.
    fn completed_without_init(&self) -> Option<&'static str> {
        None
    }
}

/// A platform hook asking the boot loop to stop.
pub(crate) struct Stop {
    pub(crate) message: String,
}

/// State visible to [`BootHooks::before_exec`].
pub(crate) struct BeforeExec<'a> {
    pub(crate) steps: u64,
    pub(crate) frames: u64,
    pub(crate) kpu_jobs: u64,
    pub(crate) output: &'a [u8],
    pub(crate) stop: &'a AtomicBool,
}

/// State visible to [`BootHooks::after_uart`].
pub(crate) struct AfterUart<'a> {
    pub(crate) steps: u64,
    pub(crate) output: &'a [u8],
    pub(crate) aux_output: &'a [u8],
    pub(crate) devices_idle: bool,
    pub(crate) stop: &'a AtomicBool,
}

/// Media devices attached to the root machine.
pub(crate) struct MediaStats {
    pub(crate) frames: u64,
    pub(crate) kpu_jobs: u64,
    pub(crate) first_checksum: u32,
}

/// A realized unit exposing a component profile hook.
pub(crate) struct ProfileDevice {
    key: &'static str,
    label: &'static str,
    unit: Arc<Mutex<Box<dyn Unit>>>,
    config_json: String,
}

impl ProfileDevice {
    /// Wrap a realized unit when it exposes a profile hook.
    pub(crate) fn from_unit(unit: Arc<Mutex<Box<dyn Unit>>>, config: &Value) -> Option<Self> {
        let (key, label) = {
            let guard = unit.lock_or_recover();
            let hook = guard.profile_hook()?;
            (hook.profile_key(), hook.profile_label())
        };
        let config_json = serde_json::to_string(config).unwrap_or_else(|_| "null".to_string());
        Some(Self {
            key,
            label,
            unit,
            config_json,
        })
    }

    fn with_hook<R>(&self, f: impl FnOnce(&dyn ProfileHook) -> R) -> Option<R> {
        let guard = self.unit.lock_or_recover();
        let hook = guard.profile_hook()?;
        Some(f(hook))
    }

    /// Profile key (`kpu`, `ai2d`, ...).
    pub(crate) fn key(&self) -> &'static str {
        self.key
    }

    /// Display label (`KPU`, `AI2D`, ...).
    pub(crate) fn label(&self) -> &'static str {
        self.label
    }

    /// Active model name.
    pub(crate) fn model(&self) -> &'static str {
        self.with_hook(|hook| hook.model_name())
            .unwrap_or("unknown")
    }

    /// Completed job count.
    pub(crate) fn jobs(&self) -> u64 {
        self.with_hook(|hook| hook.jobs()).unwrap_or(0)
    }

    /// Component-owned summary fields.
    pub(crate) fn summary(&self) -> String {
        self.with_hook(|hook| hook.summary()).unwrap_or_default()
    }

    fn supports_report(&self) -> bool {
        self.with_hook(|hook| hook.supports_report())
            .unwrap_or(false)
    }

    fn write_report(&self, dir: &Path, label: &str) -> Result<(), String> {
        self.with_hook(|hook| {
            hook.write_report(&ProfileReportRequest {
                dir,
                label,
                config_json: &self.config_json,
            })
        })
        .unwrap_or_else(|| Err("unit no longer exposes a profile hook".to_string()))
    }

    fn snapshot(&self) -> Option<Box<dyn Any + Send + Sync>> {
        self.with_hook(|hook| hook.report_snapshot()).flatten()
    }
}

/// End-of-run device state exposed to [`BootHooks::finish`].
pub(crate) struct Finish<'a> {
    pub(crate) devices: &'a [ProfileDevice],
    pub(crate) media: Option<MediaStats>,
}

/// Select the generic hook profile for a manifest profile block.
pub(crate) fn resolve(data: Option<&ProfileDesc>) -> Profile {
    Profile {
        data: data.cloned(),
    }
}

struct PerfOptions {
    reports: BTreeMap<String, String>,
    labels: BTreeMap<String, String>,
    profile_labels: BTreeMap<String, String>,
    pipeline_frames: u64,
}

struct ConfiguredHooks {
    profile_name: String,
    media_frame_limit: Option<u64>,
    media_job_target: Option<u64>,
    media_kpu_baseline: Option<u64>,
    media_limit_steps: Option<u64>,
    media_chain_completed: bool,
    init_marker: Vec<u8>,
    ai_done_marker: Vec<u8>,
    ai_stop_at_done: bool,
    ai_done_seen: bool,
    aux_tail: Vec<u8>,
    perf: PerfOptions,
}

impl ConfiguredHooks {
    fn new(data: Option<&ProfileDesc>, parsed: &ParsedArgs) -> Result<Self, String> {
        let profile_name = data
            .map(|profile| profile.name.clone())
            .unwrap_or_else(|| "generic".to_string());
        let media_frame_limit = parsed
            .str("--media-frames")
            .and_then(|value| value.parse::<u64>().ok());
        let media_job_target = parsed
            .str("--media-jobs")
            .and_then(|value| value.parse::<u64>().ok());
        let pipeline_frames = match parsed.str("--pipeline-frames") {
            Some(value) => value.parse::<u64>().map_err(|_| {
                format!("--pipeline-frames expects a positive integer, got '{value}'")
            })?,
            None => 1,
        };
        if pipeline_frames == 0 {
            return Err("--pipeline-frames must be positive".to_string());
        }
        let ai_stop_at_done = parsed.flag("--ai-stop-at-done");
        if ai_stop_at_done && parsed.str("--aux-uart-log").is_none() {
            return Err("--ai-stop-at-done requires --aux-uart-log".to_string());
        }
        let init_marker = data
            .and_then(|profile| profile.stop.media_init_marker.clone())
            .map(String::into_bytes)
            .unwrap_or_else(|| DEFAULT_INIT_MARKER.to_vec());
        let ai_done_marker = data
            .and_then(|profile| profile.stop.ai_done_marker.clone())
            .map(String::into_bytes)
            .unwrap_or_else(|| DEFAULT_AI_DONE_MARKER.to_vec());
        let profile_labels = data
            .map(|profile| profile.perf.labels.clone())
            .unwrap_or_default();
        let mut reports = BTreeMap::new();
        let mut labels = BTreeMap::new();
        for (name, value) in parsed.valued() {
            if let Some(key) = name
                .strip_prefix("--")
                .and_then(|rest| rest.strip_suffix("-perf-report"))
            {
                reports.entry(key.to_string()).or_insert(value);
            } else if let Some(key) = name
                .strip_prefix("--")
                .and_then(|rest| rest.strip_suffix("-perf-label"))
            {
                labels.entry(key.to_string()).or_insert(value);
            }
        }
        let perf = PerfOptions {
            reports,
            labels,
            profile_labels,
            pipeline_frames,
        };
        Ok(Self {
            profile_name,
            media_frame_limit,
            media_job_target,
            media_kpu_baseline: None,
            media_limit_steps: None,
            media_chain_completed: false,
            init_marker,
            ai_done_marker,
            ai_stop_at_done,
            ai_done_seen: false,
            aux_tail: Vec::new(),
            perf,
        })
    }

    fn report_label(&self, key: &str, devices: &[ProfileDevice]) -> String {
        if let Some(label) = self.perf.labels.get(key) {
            return label.clone();
        }
        if let Some(label) = self.perf.profile_labels.get(key) {
            return label.clone();
        }
        if devices.first().map(ProfileDevice::key) == Some(key) {
            self.profile_name.clone()
        } else {
            format!("{}-{}", self.profile_name, key)
        }
    }
}

impl BootHooks for ConfiguredHooks {
    fn begin_boot(&mut self) {
        self.media_kpu_baseline = None;
        self.media_limit_steps = None;
        self.ai_done_seen = false;
        self.aux_tail.clear();
    }

    fn frame_limit(&self) -> Option<u64> {
        self.media_frame_limit
    }

    fn before_exec(&mut self, ctx: &mut BeforeExec<'_>) -> Option<Stop> {
        let limit = self.media_frame_limit?;
        if ctx.frames < limit {
            return None;
        }
        let jobs = ctx.kpu_jobs;
        if self.media_kpu_baseline.is_none() {
            self.media_kpu_baseline = Some(jobs);
            self.media_limit_steps = Some(ctx.steps);
        }
        if ctx.stop.load(Ordering::Relaxed) {
            return None;
        }
        let linux_ready = contains(ctx.output, &self.init_marker);
        let jobs_done = match self.media_job_target {
            Some(target) => jobs >= target,
            None => jobs > self.media_kpu_baseline.unwrap_or(0) && linux_ready,
        };
        if jobs_done {
            self.media_chain_completed = self.media_job_target.is_some();
            return Some(Stop {
                message: format!(
                    "{}-media: frame limit reached: frames={} kpu_jobs={}",
                    self.profile_name, ctx.frames, jobs
                ),
            });
        }
        if let Some(seen) = self.media_limit_steps {
            if ctx.steps.saturating_sub(seen) > 1_000_000_000 {
                return Some(Stop {
                    message: format!(
                        "{}-media: frame limit reached without a KPU completion: \
                         frames={} kpu_jobs={}",
                        self.profile_name, ctx.frames, jobs
                    ),
                });
            }
        }
        None
    }

    fn after_uart(&mut self, ctx: &mut AfterUart<'_>) -> Option<Stop> {
        if !self.ai_stop_at_done {
            return None;
        }
        if !ctx.aux_output.is_empty() {
            self.aux_tail.extend_from_slice(ctx.aux_output);
            if contains(&self.aux_tail, &self.ai_done_marker) {
                self.ai_done_seen = true;
            }
            let keep = 64.max(self.ai_done_marker.len().saturating_sub(1));
            if self.aux_tail.len() > keep {
                let excess = self.aux_tail.len() - keep;
                self.aux_tail.drain(..excess);
            }
        }
        if self.ai_done_seen
            && !ctx.stop.load(Ordering::Relaxed)
            && ctx.devices_idle
            && contains(ctx.output, &self.init_marker)
        {
            return Some(Stop {
                message: format!(
                    "{}-ai: done marker reached; stopping (steps={})",
                    self.profile_name, ctx.steps
                ),
            });
        }
        None
    }

    fn finish(&mut self, ctx: &Finish<'_>) {
        if let Some(media) = ctx.media.as_ref() {
            info!(
                target: "boot",
                "{}-media: summary frames={} kpu_jobs={} first_sum=0x{:08x}",
                self.profile_name,
                media.frames,
                media.kpu_jobs,
                media.first_checksum
            );
        }
        let composers = rhetsim_builtin::profile_composers();
        for device in ctx.devices {
            info!(
                target: "boot",
                "{}-{}: {}",
                self.profile_name,
                device.key(),
                device.summary()
            );
            if let Some(report_dir) = self.perf.reports.get(device.key()) {
                let label = self.report_label(device.key(), ctx.devices);
                if device.supports_report() {
                    if let Err(error) = device.write_report(Path::new(report_dir), &label) {
                        error!(
                            target: "boot",
                            "{}: failed to write the {} perf report: {error}",
                            self.profile_name,
                            device.label()
                        );
                    }
                } else {
                    error!(
                        target: "boot",
                        "--{}-perf-report requires the performance {} model",
                        device.key(),
                        device.label()
                    );
                }
            }
        }
        for key in self.perf.reports.keys() {
            if ctx.devices.iter().any(|device| device.key() == key)
                || composers
                    .iter()
                    .any(|composer| composer.profile_key() == key.as_str())
            {
                continue;
            }
            error!(
                target: "boot",
                "--{}-perf-report requires the performance {} model",
                key,
                key.to_ascii_uppercase()
            );
        }
        for composer in composers {
            let key = composer.profile_key();
            let Some(report_dir) = self.perf.reports.get(key) else {
                continue;
            };
            let label = self.report_label(key, ctx.devices);
            let stages: Vec<CompositeStage> = ctx
                .devices
                .iter()
                .map(|device| CompositeStage {
                    key: device.key(),
                    config_json: device.config_json.clone(),
                    snapshot: device.snapshot(),
                })
                .collect();
            match composer.write_report(&CompositeReportRequest {
                dir: Path::new(report_dir),
                label: &label,
                profile_name: &self.profile_name,
                frames: self.perf.pipeline_frames,
                stages: &stages,
            }) {
                Ok(summary) => info!(
                    target: "boot",
                    "{}-{}: {}",
                    self.profile_name,
                    key,
                    summary
                ),
                Err(error) => error!(target: "boot", "{error}"),
            }
        }
    }

    fn completed_without_init(&self) -> Option<&'static str> {
        self.media_chain_completed
            .then_some("media chain completed before the Linux init process")
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::backend::execution::BackendKind;
    use rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
    use rhetsim_core::unit::UnitId;
    use rhetsim_kit::{Clock, ComponentBuildCtx, ComponentFactory, DomainPath};
    use rhetsim_manifest::ProfileDesc;
    use serde_json::json;

    fn build_unit(kind: &str, fidelity: FidelityLevel) -> Arc<Mutex<Box<dyn Unit>>> {
        let catalog = crate::composition::catalog::catalog().expect("catalog");
        let class = catalog.get(kind).expect("component class");
        let ComponentFactory::Unit(factory) = class.factory_for(fidelity) else {
            panic!("{kind} is not a unit component");
        };
        let unit_id = UnitId::new("unit0");
        let domain = DomainPath::root();
        let config = json!({});
        let ctx = ComponentBuildCtx {
            id: &unit_id,
            domain: &domain,
            kind,
            config: &config,
            backend: BackendKind::Functional,
            timing: TimingKind::Untimed,
            fidelity,
            manifest_dir: Path::new("."),
            boot: None,
            mem_bus: None,
            world: Default::default(),
            function_reset: None,
            clock: Some(Clock::manual()),
            timeline: None,
            trace_sink: None,
            services: Default::default(),
        };
        let unit = factory(&ctx).expect("build component");
        Arc::new(Mutex::new(unit))
    }

    #[test]
    fn profile_hooks_summarize_and_write_component_reports() {
        let kpu = ProfileDevice::from_unit(
            build_unit("rhetsim-accel-kpu", FidelityLevel::Functional),
            &json!({}),
        )
        .expect("functional KPU hook");
        assert_eq!(kpu.key(), "kpu");
        assert_eq!(kpu.label(), "KPU");
        assert_eq!(kpu.model(), "functional");
        assert_eq!(
            kpu.summary(),
            "model=functional jobs=0 failed_jobs=0 kpu_steps=0 last_duration_ns=0"
        );
        assert!(!kpu.supports_report());

        let ai2d = ProfileDevice::from_unit(
            build_unit("rhetsim-accel-ai2d", FidelityLevel::Functional),
            &json!({}),
        )
        .expect("functional AI2D hook");
        assert_eq!(ai2d.key(), "ai2d");
        assert_eq!(ai2d.label(), "AI2D");
        assert_eq!(
            ai2d.summary(),
            "model=functional jobs=0 failed_jobs=0 output_pixels=0 pad_pixels=0 taps=0 \
             src_bytes=0 dst_bytes=0 dma_reads=0 dma_writes=0 last_duration_ns=0"
        );
        assert!(!ai2d.supports_report());

        let perf_kpu = ProfileDevice::from_unit(
            build_unit("rhetsim-accel-kpu", FidelityLevel::Loose),
            &json!({}),
        )
        .expect("performance KPU hook");
        assert_eq!(perf_kpu.model(), "performance");
        assert_eq!(
            perf_kpu.summary(),
            "model=performance jobs=0 failed_jobs=0 kpu_steps=0 last_duration_ns=0"
        );
        assert!(perf_kpu.supports_report());

        let perf_ai2d = ProfileDevice::from_unit(
            build_unit("rhetsim-accel-ai2d", FidelityLevel::Loose),
            &json!({}),
        )
        .expect("performance AI2D hook");
        assert_eq!(perf_ai2d.model(), "performance");
        assert_eq!(
            perf_ai2d.summary(),
            "model=performance jobs=0 failed_jobs=0 output_pixels=0 pad_pixels=0 taps=0 \
             src_bytes=0 dst_bytes=0 dma_reads=0 dma_writes=0 last_duration_ns=0"
        );
        assert!(perf_ai2d.supports_report());

        let dir =
            std::env::temp_dir().join(format!("rhetsim-profile-hooks-{}", std::process::id()));
        let kpu_dir = dir.join("kpu");
        let ai2d_dir = dir.join("ai2d");
        let pipeline_dir = dir.join("pipeline");
        let mut labeled = profile();
        labeled
            .perf
            .labels
            .insert("kpu".to_string(), "k230".to_string());
        labeled
            .perf
            .labels
            .insert("ai2d".to_string(), "k230-ai2d".to_string());
        labeled
            .perf
            .labels
            .insert("pipeline".to_string(), "k230-pipeline".to_string());
        let mut hooks = ConfiguredHooks::new(
            Some(&labeled),
            &args(&[
                "--kpu-perf-report",
                kpu_dir.to_str().expect("path"),
                "--ai2d-perf-report",
                ai2d_dir.to_str().expect("path"),
                "--pipeline-perf-report",
                pipeline_dir.to_str().expect("path"),
            ]),
        )
        .expect("hooks");
        hooks.finish(&Finish {
            devices: &[perf_kpu, perf_ai2d],
            media: None,
        });
        for path in [
            kpu_dir.join("k230-perf.json"),
            kpu_dir.join("k230-perf.md"),
            ai2d_dir.join("k230-ai2d-perf.json"),
            ai2d_dir.join("k230-ai2d-perf.md"),
            pipeline_dir.join("k230-pipeline-perf.json"),
            pipeline_dir.join("k230-pipeline-perf.md"),
        ] {
            assert!(path.is_file(), "missing report {}", path.display());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn args(extra: &[&str]) -> ParsedArgs {
        let mut argv = vec!["rhetsim-test".to_string()];
        argv.extend(extra.iter().map(|value| value.to_string()));
        ParsedArgs::parse_for(crate::cli::Binary::Test, &argv).expect("parse test args")
    }

    fn profile() -> ProfileDesc {
        ProfileDesc {
            name: "workload".to_string(),
            ..ProfileDesc::default()
        }
    }

    #[test]
    fn ai_stop_requires_an_aux_console() {
        let result = ConfiguredHooks::new(Some(&profile()), &args(&["--ai-stop-at-done"]));
        let Err(error) = result else {
            panic!("ai stop without aux log accepted");
        };
        assert!(error.contains("requires --aux-uart-log"), "{error}");
    }

    #[test]
    fn pipeline_frames_must_be_positive() {
        let result = ConfiguredHooks::new(Some(&profile()), &args(&["--pipeline-frames", "0"]));
        let Err(error) = result else {
            panic!("zero pipeline frames accepted");
        };
        assert!(error.contains("must be positive"), "{error}");
    }

    #[test]
    fn frame_limit_and_labels_come_from_args_or_profile() {
        let hooks =
            ConfiguredHooks::new(Some(&profile()), &args(&["--media-frames", "3"])).expect("hooks");
        assert_eq!(hooks.frame_limit(), Some(3));
        assert_eq!(hooks.report_label("kpu", &[]), "workload-kpu");
        assert_eq!(hooks.report_label("pipeline", &[]), "workload-pipeline");

        let mut labeled = profile();
        labeled
            .perf
            .labels
            .insert("kpu".to_string(), "k230".to_string());
        let hooks = ConfiguredHooks::new(Some(&labeled), &args(&[])).expect("hooks");
        assert_eq!(hooks.report_label("kpu", &[]), "k230");
    }

    #[test]
    fn legacy_flags_canonicalize_to_generic_options() {
        let hooks = ConfiguredHooks::new(
            Some(&profile()),
            &args(&["--k230-media-frames", "2", "--k230-perf-label", "legacy"]),
        )
        .expect("hooks");
        assert_eq!(hooks.frame_limit(), Some(2));
        assert_eq!(
            hooks.perf.labels.get("kpu").map(String::as_str),
            Some("legacy")
        );
    }
}
