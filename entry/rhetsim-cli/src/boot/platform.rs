//! Unified boot platform: realization, free-running scopes, and hooks.
//!
//! All documents run through the same control-plane path
//! (`Realizer -> BuiltPlatform -> Scheduler`). Boot documents attach one
//! free-running scope per executable domain and a platform hook that
//! services console I/O, scripted input, power control, hotplug slots, boot
//! sequencing, media profile hooks and memory dumps between scheduler
//! quanta.

use crate::boot::console::{self, ConsoleState, SharedSink};
use crate::boot::hotplug::{parse_slot_actions, BootSlotAction};
use crate::boot::plan::{boot_plan, BootPlan};
use crate::boot::power;
use crate::cli::args::ParsedArgs;
use crate::cli::logging::Options as DiagOptions;
use crate::composition::catalog::catalog;
use crate::mttcg::{self, MttcgConfig, MttcgMode};
use crate::profiles::{self, BootHooks, ProfileDevice};
use crate::{
    dump_guest_memory, dump_guest_memory_bin, IDLE_BATCH_JUMP, IDLE_HORIZON_TICKS, INIT_OK_MARKER,
    TIMEBASE_HZ,
};
use rhetsim_control::{
    initialize_scope_power, BuiltPlatform, OrchestrationError, PlatformBootBackend,
    PlatformBootOps, PlatformHooks, RuntimeContext,
};
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingCoordinator};
use rhetsim_core::host::{ConsoleIo, ExitKind, ExitRequest, HostMemory, ShutdownSink};
use rhetsim_core::irq::TimerSource;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_kit::{DomainPath, ExecutionScopeKind, ScopeId};

use rhetsim_manifest::{DomainView, ExpandedManifest, ManifestDocument};
use rhetsim_realizer::BootDomainRole;
use rhetsim_runtime::mttcg::MttcgTuning;
use rhetsim_runtime::{BootSequencer, Scheduler};
use std::io::Write as IoWrite;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};

mod attach;
mod hooks;
mod prepare;
use prepare::boot_services_required;

/// Filled by the platform before each scheduler quantum.
struct OutputBuffers {
    root: Vec<u8>,
    children: Vec<Vec<u8>>,
}

/// Entry-owned boot configuration parsed once per run.
pub(crate) struct PreparedBoot {
    pub(crate) expanded: Arc<ExpandedManifest>,
    pub(crate) catalog: Arc<rhetsim_kit::ComponentCatalog>,
    pub manifest_dir: PathBuf,
    pub(crate) interactive: bool,
    pub(crate) session_mode: bool,
    /// The root CPU engine paces idle in real time and skips UART draining.
    pub(crate) root_engine_interactive: bool,
    pub(crate) console: ConsoleState,
    pub(crate) active_children: Vec<DomainPath>,
    /// Execution domains that share the root device set (declarative
    /// `[domains.shared_devices] domain = "root"`).
    pub(crate) shared_boot_domains: Vec<DomainPath>,
    pub(crate) mem_dumps: Vec<(u64, usize)>,
    pub(crate) mem_bin_dumps: Vec<(u64, usize, String)>,
    pub(crate) slot_actions: Vec<BootSlotAction>,
    pub(crate) mttcg: MttcgConfig,
    pub(crate) mttcg_active: bool,
    pub(crate) jit_disabled: bool,
    pub(crate) jit_hot_threshold: Option<u32>,
    pub(crate) big_core: Option<BigCoreImage>,
    pub(crate) local_core_view: bool,
    pub(crate) max_steps: u64,
    pub(crate) max_reboots: u64,
    pub(crate) frame_limit: Option<u64>,
    pub(crate) sequence: Vec<rhetsim_core::unit::BootStep>,
    pub(crate) early_stop_on_init: bool,
    pub(crate) aux_console_enabled: bool,
}

pub(crate) struct BigCoreImage {
    pub(crate) data: Vec<u8>,
    pub(crate) addr: u64,
}

/// Shared per-run state across reboots and platform hooks.
struct BootShared {
    hooks: Box<dyn BootHooks>,
    buffers: Arc<Mutex<OutputBuffers>>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
    steps_total: u64,
    idle_ticks_total: u64,
    reboots: u64,
    exit_time_ns: u64,
    last_pc: u64,
    last_halted: bool,
    pending_exit: Option<ExitRequest>,
    last_request: Option<ExitRequest>,
    exit_delivered: bool,
    poweroff: bool,
    guest_failure: bool,
    reset_exhausted: bool,
    child_stop_completed: bool,
    child_tails: Vec<Vec<u8>>,
    child_marker_seen: Vec<bool>,
    dump_dram: Option<Arc<dyn HostMemory>>,
    dump_base: u64,
    finalized: bool,
}

/// Hooks + free-running specs attached to a realized boot platform.
pub(crate) struct BootPlatformHooks {
    prep: Arc<PreparedBoot>,
    shared: Arc<Mutex<BootShared>>,
    buffers: Arc<Mutex<OutputBuffers>>,
    root_scope: ScopeId,
    child_scopes: Vec<ScopeId>,
    /// Earliest guest tick at which the next platform hook action is due.
    hook_deadline: Arc<AtomicU64>,
    child_halted_logged: Vec<bool>,
    root_stop: Arc<AtomicBool>,
    root_uart: Arc<dyn ConsoleIo>,
    aux_uart: Option<Arc<dyn ConsoleIo>>,
    child_uarts: Vec<Arc<dyn ConsoleIo>>,
    child_timers: Vec<Arc<dyn TimerSource>>,
    timer: Arc<dyn TimerSource>,
    exit_sinks: Vec<Arc<dyn ShutdownSink>>,
    timing: Arc<TimingCoordinator>,
    metrics_units: Vec<Arc<Mutex<Box<dyn Unit>>>>,
    profile_devices: Vec<ProfileDevice>,
    dump_dram: Option<Arc<dyn HostMemory>>,
    dump_base: u64,
    slots_next_action: usize,
    uart_input_sent: bool,
    aux_input_sent: bool,
    timed_uart_sent: Vec<bool>,
    timed_aux_sent: Vec<bool>,
    child_input_sent: Vec<bool>,
    child_scans: Vec<usize>,
    dump_done: bool,
    device_error: Arc<Mutex<Option<String>>>,
}

/// A prepared run: folded document, expanded manifest and optional boot
/// runtime configuration shared by quick/manifest/scenario paths.
pub struct RunPreparation {
    pub document: ManifestDocument,
    pub manifest_dir: PathBuf,
    pub(crate) canonical: Option<Arc<rhetsim_control::CanonicalEventRecorder>>,
    pub(crate) expanded: Option<Arc<ExpandedManifest>>,
    pub(crate) boot: Option<Arc<PreparedBoot>>,
    /// Digest of the effective manifest after applied CLI overrides.
    pub manifest_digest: Option<String>,
    /// Digest of the applied CLI overrides, if any.
    pub overrides_digest: Option<String>,
    /// Explicit `-m` memory override for DTB memory-node patching.
    pub(crate) memory_override: Option<u64>,
    buffers: Arc<Mutex<OutputBuffers>>,
    shared: Option<Arc<Mutex<BootShared>>>,
}

/// Interactive/session mode and reboot options for boot preparation.
#[derive(Clone, Copy, Debug, Default)]
pub struct BootPreparationOptions {
    pub interactive: bool,
    pub session_mode: bool,
    pub max_reboots: u64,
}

impl RunPreparation {
    pub fn new(
        document: &ManifestDocument,
        manifest_dir: &Path,
        parsed: &ParsedArgs,
        diag: &DiagOptions,
        options: BootPreparationOptions,
        canonical: Option<Arc<rhetsim_control::CanonicalEventRecorder>>,
    ) -> Result<Self, crate::cli::CliError> {
        let document = document.clone();
        let mut buffers = OutputBuffers {
            root: Vec::new(),
            children: Vec::new(),
        };
        if boot_services_required(&document, parsed) {
            let mut expanded =
                crate::expand_document(&document).map_err(crate::cli::CliError::runtime)?;
            let overrides = crate::boot_overrides_from_args(parsed)?;
            let catalog = crate::catalog().map_err(crate::cli::CliError::runtime)?;
            rhetsim_control::apply_boot_overrides(&mut expanded, &overrides, &catalog)
                .map_err(crate::cli::CliError::usage)?;
            let manifest_digest = crate::monitor::expanded_manifest_digest(&expanded);
            let overrides_digest = overrides.digest();
            let memory_override = overrides.memory;
            let expanded = Arc::new(expanded);
            let plan = boot_plan(&expanded, manifest_dir).map_err(crate::cli::CliError::runtime)?;
            let (prep, hooks) = PreparedBoot::prepare(
                Arc::clone(&expanded),
                manifest_dir,
                parsed,
                diag,
                options,
                &plan,
            )?;
            buffers.children = vec![Vec::new(); prep.active_children.len()];
            let buffers = Arc::new(Mutex::new(buffers));
            let child_count = prep.active_children.len();
            #[allow(clippy::arc_with_non_send_sync)]
            let shared = Arc::new(Mutex::new(BootShared {
                hooks,
                buffers: Arc::clone(&buffers),
                timeline: None,
                steps_total: 0,
                idle_ticks_total: 0,
                reboots: 0,
                exit_time_ns: 0,
                last_pc: 0,
                last_halted: false,
                pending_exit: None,
                last_request: None,
                exit_delivered: false,
                poweroff: false,
                guest_failure: false,
                reset_exhausted: false,
                child_stop_completed: false,
                child_tails: vec![Vec::new(); child_count],
                child_marker_seen: vec![false; prep.console.child_stop_markers.len()],
                dump_dram: None,
                dump_base: 0,
                finalized: false,
            }));
            Ok(Self {
                document,
                manifest_dir: manifest_dir.to_path_buf(),
                canonical,
                expanded: Some(expanded),
                boot: Some(Arc::new(prep)),
                manifest_digest,
                overrides_digest,
                memory_override,
                buffers,
                shared: Some(shared),
            })
        } else {
            let manifest_digest = crate::monitor::manifest_digest(&document);
            Ok(Self {
                document,
                manifest_dir: manifest_dir.to_path_buf(),
                canonical,
                expanded: None,
                boot: None,
                manifest_digest,
                overrides_digest: None,
                memory_override: None,
                buffers: Arc::new(Mutex::new(buffers)),
                shared: None,
            })
        }
    }

    /// Options step budget for boot documents.
    pub fn boot_steps(&self) -> Option<u64> {
        self.boot.as_ref().map(|prep| prep.max_steps)
    }

    /// Total instruction steps accumulated by the boot hooks across reboots.
    pub fn steps_total(&self) -> u64 {
        self.shared
            .as_ref()
            .map(|shared| shared.lock_or_recover().steps_total)
            .unwrap_or(0)
    }

    /// Build a fresh platform for one boot.
    pub fn build_platform(
        &self,
        checker_mode: rhetsim_core::checker::CheckerMode,
        timeline: Option<rhetsim_core::time::TimelineHandle>,
    ) -> Result<BuiltPlatform, OrchestrationError> {
        let component_catalog = catalog()?;
        let document = if self.boot.is_some() {
            let expanded = self
                .expanded
                .as_ref()
                .ok_or_else(|| "boot preparation is missing the expanded manifest".to_string())?;
            ManifestDocument::Expanded((**expanded).clone())
        } else {
            self.document.clone()
        };
        let mut built = rhetsim_control::execute::build_platform(
            &document,
            &self.manifest_dir,
            checker_mode,
            timeline.clone(),
            component_catalog,
            self.canonical.clone(),
            self.memory_override,
        )?;
        if let Some(prep) = &self.boot {
            let shared = self.shared.as_ref().expect("boot shared state");
            {
                let mut shared = shared.lock_or_recover();
                shared.timeline = timeline.clone();
            }
            let expanded = self
                .expanded
                .as_ref()
                .ok_or_else(|| "boot preparation is missing the expanded manifest".to_string())?;
            attach::attach_boot(&mut built, expanded, prep, &self.buffers, shared, timeline)?;
        }
        Ok(built)
    }

    /// Finalize a completed boot run: verdict, dumps and exit timeline events.
    pub(crate) fn finish(
        &self,
        timeline: Option<&rhetsim_core::time::TimelineHandle>,
    ) -> Result<(), crate::cli::CliError> {
        let Some(prep) = &self.boot else {
            return Ok(());
        };
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let mut shared = shared.lock_or_recover();
        if shared.finalized {
            return Ok(());
        }
        shared.finalized = true;
        if let Some(dram) = &shared.dump_dram {
            if prep.console.dump_at_ticks.is_none() {
                dump_guest_memory(dram.as_ref(), shared.dump_base, &prep.mem_dumps);
            }
            dump_guest_memory_bin(dram.as_ref(), shared.dump_base, &prep.mem_bin_dumps);
        }
        if let Some(handle) = timeline {
            let mut timeline = handle.lock_or_recover();
            timeline.record(
                shared.exit_time_ns,
                rhetsim_core::time::ClockDomain::Sim,
                "boot.exit",
                format!(
                    "steps={} idle_ticks={} poweroff={} failure={} reset_exhausted={}",
                    shared.steps_total,
                    shared.idle_ticks_total,
                    shared.poweroff,
                    shared.guest_failure,
                    shared.reset_exhausted
                ),
            );
        }
        if prep.interactive {
            info!(
                target: "boot",
                "Exited ({} steps, {} harts, {} idle ticks)",
                shared.steps_total,
                0,
                shared.idle_ticks_total
            );
            if shared.guest_failure {
                return Err(crate::cli::CliError::runtime("guest reported failure"));
            }
            return Ok(());
        }
        // Flush the batch console sink.
        {
            let mut sink = prep.console.root_sink.lock_or_recover();
            if let Some(writer) = sink.as_mut() {
                let _ = writer.flush();
            }
        }
        if let Some(path) = prep.console.uart_log_path.as_deref() {
            info!(
                target: "console",
                "UART output written to {} ({} bytes)",
                path,
                shared.buffers.lock_or_recover().root.len()
            );
        }
        info!(
            target: "boot",
            steps = shared.steps_total,
            idle_ticks = shared.idle_ticks_total,
            halted = shared.last_halted,
            pc = format_args!("0x{:X}", shared.last_pc),
            "simulation finished"
        );
        if shared.guest_failure {
            return Err(crate::cli::CliError::runtime("guest reported failure"));
        }
        if !prep.console.child_stop_markers.is_empty() {
            if shared.child_stop_completed {
                info!(target: "boot", "Boot SUCCESS: child stop marker(s) reached");
                return Ok(());
            }
            warn!(
                target: "boot",
                "Boot INCOMPLETE: child stop markers were not reached ({} bytes output in {} steps)",
                shared.buffers.lock_or_recover().root.len(),
                shared.steps_total
            );
            return Err(crate::cli::CliError::runtime(
                "child stop markers were not reached",
            ));
        }
        if shared.poweroff {
            info!(target: "boot", "Boot SUCCESS: guest powered off");
            return Ok(());
        }
        if shared.reset_exhausted {
            return Ok(());
        }
        let output = shared.buffers.lock_or_recover().root.clone();
        let output_str = String::from_utf8_lossy(&output);
        if output_str.contains("as init process") {
            info!(target: "boot", "Boot SUCCESS: Linux started its init process");
        } else if let Some(reason) = shared.hooks.completed_without_init() {
            info!(target: "boot", "Boot SUCCESS: {reason}");
        } else {
            warn!(
                target: "boot",
                "Boot INCOMPLETE: Linux never started an init process ({} bytes output in {} steps)",
                output.len(),
                shared.steps_total
            );
            return Err(crate::cli::CliError::runtime(
                "Linux never started an init process",
            ));
        }
        Ok(())
    }
}

fn record_timeline_handle(
    handle: &Option<rhetsim_core::time::TimelineHandle>,
    time_ns: u64,
    kind: &str,
    detail: impl Into<String>,
) {
    if let Some(handle) = handle {
        {
            let mut timeline = handle.lock_or_recover();
            timeline.record(time_ns, rhetsim_core::time::ClockDomain::Sim, kind, detail);
        }
    }
}

pub fn tail_has_marker_line(tail: &[u8], marker: &[u8]) -> bool {
    tail.split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r".as_slice()).unwrap_or(line) == marker)
}
