//! Unified boot platform: realization, free-running scopes, and hooks.
//!
//! All documents run through the same control-plane path
//! (`Realizer -> BuiltPlatform -> Scheduler`). Boot documents attach one
//! free-running scope per executable RISC-V domain and a platform hook that
//! services console I/O, scripted input, power control, hotplug slots, boot
//! sequencing, media profile hooks and memory dumps between scheduler
//! quanta.

use crate::boot::console::{self, ConsoleState, SharedSink};
use crate::boot::find_shared;
use crate::boot::hotplug::{parse_slot_actions, BootSlotAction};
use crate::boot::plan::{boot_plan, BootPlan};
use crate::boot::power;
use crate::cli::args::ParsedArgs;
use crate::cli::logging::Options as DiagOptions;
use crate::composition::catalog::catalog;
use crate::mttcg::{self, MttcgConfig, MttcgMode};
use crate::profiles::{self, BootHooks, ProfileDevice};
use crate::{
    clint_ticks_to_ns, dump_guest_memory, dump_guest_memory_bin, IDLE_BATCH_JUMP,
    IDLE_BATCH_ROUNDS, IDLE_HORIZON_TICKS, IDLE_SLICE_TICKS, INIT_OK_MARKER, TIMEBASE_HZ,
};
use rhetsim_control::{
    initialize_scope_power, BuiltPlatform, PlatformBootBackend, PlatformBootOps, PlatformHooks,
    RuntimeContext,
};
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::boot::BootProtocol;
use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingCoordinator};
use rhetsim_core::host::{ConsoleIo, HostMemory};
use rhetsim_core::irq::HartIrqProvider;
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_kit::{DomainPath, ExecutionScopeKind, ScopeId};

use rhetsim_builtin::boot::{Clint, Plic, ResetRequest, RiscvCpu, SiFiveTest};
use rhetsim_manifest::{BootDomainRole, DomainView, ExpandedManifest, ManifestDocument};
use rhetsim_runtime::mttcg::MttcgTuning;
use rhetsim_runtime::{BootSequencer, FreeRunningScope, Scheduler};
use std::io::Write as IoWrite;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};

mod attach;
mod hooks;

/// Filled by the platform before each scheduler quantum.
struct OutputBuffers {
    root: Vec<u8>,
    children: Vec<Vec<u8>>,
}

/// Entry-owned boot configuration parsed once per run.
pub(crate) struct PreparedBoot {
    pub(crate) expanded: Arc<ExpandedManifest>,
    pub(crate) manifest_dir: PathBuf,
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
    timeline_base_ns: u64,
    exit_time_ns: u64,
    last_pc: u64,
    last_halted: bool,
    last_request: Option<ResetRequest>,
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
    child_clints: Vec<Arc<Clint>>,
    clint: Arc<Clint>,
    finisher: Option<Arc<SiFiveTest>>,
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
pub(crate) struct RunPreparation {
    pub(crate) document: ManifestDocument,
    pub(crate) manifest_dir: PathBuf,
    pub(crate) expanded: Option<Arc<ExpandedManifest>>,
    pub(crate) boot: Option<Arc<PreparedBoot>>,
    buffers: Arc<Mutex<OutputBuffers>>,
    shared: Option<Arc<Mutex<BootShared>>>,
}

impl RunPreparation {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        document: &ManifestDocument,
        manifest_dir: &Path,
        parsed: &ParsedArgs,
        diag: &DiagOptions,
        interactive: bool,
        session_mode: bool,
        max_reboots: u64,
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
            rhetsim_control::apply_boot_overrides(&mut expanded, &overrides)
                .map_err(crate::cli::CliError::usage)?;
            let expanded = Arc::new(expanded);
            let plan = boot_plan(&expanded, manifest_dir).map_err(crate::cli::CliError::runtime)?;
            let (prep, hooks) = PreparedBoot::prepare(
                Arc::clone(&expanded),
                manifest_dir,
                parsed,
                diag,
                interactive,
                session_mode,
                max_reboots,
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
                timeline_base_ns: 0,
                exit_time_ns: 0,
                last_pc: 0,
                last_halted: false,
                last_request: None,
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
                expanded: Some(expanded),
                boot: Some(Arc::new(prep)),
                buffers,
                shared: Some(shared),
            })
        } else {
            Ok(Self {
                document,
                manifest_dir: manifest_dir.to_path_buf(),
                expanded: None,
                boot: None,
                buffers: Arc::new(Mutex::new(buffers)),
                shared: None,
            })
        }
    }

    /// Options step budget for boot documents.
    pub(crate) fn boot_steps(&self) -> Option<u64> {
        self.boot.as_ref().map(|prep| prep.max_steps)
    }

    /// Build a fresh platform for one boot.
    pub(crate) fn build_platform(
        &self,
        checker_mode: rhetsim_core::checker::CheckerMode,
        timeline: Option<rhetsim_core::time::TimelineHandle>,
    ) -> Result<BuiltPlatform, String> {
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
        )?;
        if let Some(prep) = &self.boot {
            let shared = self.shared.as_ref().expect("boot shared state");
            if let Ok(mut shared) = shared.lock() {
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
        timeline_output: Option<&crate::report::timeline::TimelineOutput>,
    ) -> Result<(), crate::cli::CliError> {
        let Some(prep) = &self.boot else {
            return Ok(());
        };
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let mut shared = shared.lock().unwrap_or_else(|error| error.into_inner());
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
        crate::report::timeline::record(
            timeline_output,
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
        if let Ok(mut sink) = prep.console.root_sink.lock() {
            if let Some(writer) = sink.as_mut() {
                let _ = writer.flush();
            }
        }
        if let Some(path) = prep.console.uart_log_path.as_deref() {
            info!(
                target: "console",
                "UART output written to {} ({} bytes)",
                path,
                shared.buffers.lock().map(|b| b.root.len()).unwrap_or(0)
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
                shared.buffers.lock().map(|b| b.root.len()).unwrap_or(0),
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
        let output = shared
            .buffers
            .lock()
            .map(|buffers| buffers.root.clone())
            .unwrap_or_default();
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

fn boot_services_required(document: &ManifestDocument, parsed: &ParsedArgs) -> bool {
    match document {
        ManifestDocument::Author(manifest) => {
            if manifest.boot.route == Some(rhetsim_manifest::manifest::BootRoute::Platform) {
                return false;
            }
            !manifest.boot.is_empty() || parsed.str("--firmware").is_some()
        }
        ManifestDocument::Expanded(expanded) => {
            let root_boot = expanded.root_boot();
            if root_boot.is_some_and(|boot| {
                boot.route == Some(rhetsim_manifest::manifest::BootRoute::Platform)
            }) {
                return false;
            }
            let root_booted = root_boot.is_some_and(|boot| !boot.is_empty());
            let child_booted = expanded.domains.iter().any(|domain| {
                domain.parent.is_some() && domain.boot.as_ref().is_some_and(|boot| !boot.is_empty())
            });
            root_booted || child_booted || parsed.str("--firmware").is_some()
        }
    }
}

fn reference_boot<'a>(
    expanded: &'a ExpandedManifest,
    root_boot: Option<&'a rhetsim_manifest::BootDesc>,
) -> Option<&'a rhetsim_manifest::BootDesc> {
    if root_boot.is_some_and(|boot| !boot.is_empty()) {
        return root_boot;
    }
    let plans = expanded.domain_plan().ok()?;
    plans
        .iter()
        .filter(|plan| !plan.path.is_root())
        .filter_map(|plan| plan.domain.boot.as_ref())
        .find(|boot| boot.dtb.is_some())
        .or_else(|| {
            plans
                .iter()
                .filter(|plan| !plan.path.is_root())
                .filter_map(|plan| plan.domain.boot.as_ref())
                .find(|boot| boot.firmware.is_some())
        })
}

fn resolve_asset_path(manifest_dir: &Path, path: &str) -> PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        manifest_dir.join(candidate)
    }
}

impl PreparedBoot {
    #[allow(clippy::too_many_arguments)]
    fn prepare(
        expanded: Arc<ExpandedManifest>,
        manifest_dir: &Path,
        parsed: &ParsedArgs,
        diag: &DiagOptions,
        interactive: bool,
        session_mode: bool,
        max_reboots: u64,
        plan: &BootPlan<'_>,
    ) -> Result<(Self, Box<dyn BootHooks>), crate::cli::CliError> {
        let view = plan.root.clone();
        let root_boot = expanded.root_boot().cloned();
        let reference_boot = reference_boot(&expanded, root_boot.as_ref()).cloned();
        info!(
            target: "boot",
            "boot asset plan: {} domain(s)",
            plan.boot_assets.domains.len()
        );
        let profile = profiles::resolve(view.profile());
        if profile.name() != "generic" {
            info!(target: "boot", "machine profile: {}", profile.name());
        }
        let hooks = profile
            .hooks(parsed)
            .map_err(crate::cli::CliError::runtime)?;
        let frame_limit = hooks.frame_limit();
        let aux_uart_default = profile.aux_uart_id().map(str::to_string);

        if !expanded.boundaries.is_empty() {
            let root_side_views = expanded
                .boundaries
                .iter()
                .flat_map(|boundary| boundary.sides.iter())
                .filter(|side| side.domain == "root")
                .count();
            info!(
                target: "boot",
                "boundaries: {} ({} root side views)",
                expanded.boundaries.len(),
                root_side_views
            );
            for boundary in &expanded.boundaries {
                info!(
                    target: "boot",
                    "  {} kind={}",
                    boundary.id,
                    boundary.kind.name()
                );
            }
        }
        let always_on = expanded
            .domains
            .iter()
            .filter(|domain| domain.always_on)
            .count();
        info!(
            target: "boot",
            "Power: {} grants, {} always_on",
            expanded.power_grants.len(),
            always_on
        );

        let slot_specs = expanded.slots.clone();
        for slot in &slot_specs {
            match slot.domain.as_deref() {
                Some("root") => {}
                Some(other) => {
                    return Err(crate::cli::CliError::runtime(format!(
                        "boot path hotplug slot '{}' uses domain '{other}'; only the root domain is supported",
                        slot.id
                    )));
                }
                None => {
                    return Err(crate::cli::CliError::runtime(format!(
                        "boot path hotplug slot '{}' must declare domain = \"root\"",
                        slot.id
                    )));
                }
            }
            let Some(bdf) = slot.bdf else {
                return Err(crate::cli::CliError::runtime(format!(
                    "boot path hotplug slot '{}' requires a fixed BDF",
                    slot.id
                )));
            };
            if bdf.device != 0 || bdf.function > 7 {
                return Err(crate::cli::CliError::runtime(format!(
                    "boot path hotplug slot '{}' BDF {:02x}:{:02x}.{} must use device 0 and function 0..7",
                    slot.id, bdf.bus, bdf.device, bdf.function
                )));
            }
        }

        let mem_dumps = crate::parse_mem_dumps(parsed)?;
        let mem_bin_dumps = crate::parse_mem_bin_dumps(parsed)?;
        let mttcg = mttcg::config_from_args(parsed).map_err(crate::cli::CliError::usage)?;

        let scope_plan = rhetsim_realizer::plan_scopes(
            view.expanded(),
            &catalog().map_err(crate::cli::CliError::runtime)?,
        )
        .map_err(|error| crate::cli::CliError::runtime(error.to_string()))?;
        // Domains with a FreeRunning scope are consumed by the generic
        // control-plane builder; the boot path only drives active children
        // whose scope kind is deterministic/host-driven.
        let active_children: Vec<DomainPath> = plan
            .boot_assets
            .domains
            .iter()
            .filter(|domain| domain.role == BootDomainRole::ActiveChild)
            .filter(|domain| {
                scope_plan
                    .domain_scope(&domain.path)
                    .and_then(|id| scope_plan.scope(id))
                    .is_none_or(|scope| scope.mode() != ExecutionScopeKind::FreeRunning)
            })
            .map(|domain| domain.path.clone())
            .collect();
        if !active_children.is_empty() {
            info!(
                target: "boot",
                "active child domains: {} (executed in dedicated scopes)",
                active_children.len()
            );
            for child in &active_children {
                info!(
                    target: "boot",
                    "  {}  scope={}",
                    child.as_str(),
                    scope_plan
                        .domain_scope(child)
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "-".to_string())
                );
            }
        }
        let shared_boot_domains: Vec<DomainPath> = expanded
            .domain_plan()
            .map_err(|error| crate::cli::CliError::runtime(error.to_string()))?
            .into_iter()
            .filter(|plan| !plan.path.is_root())
            .filter(|plan| {
                plan.execution != rhetsim_kit::ExecutionBinding::Passive
                    && DomainView::at(&expanded, &plan.path)
                        .ok()
                        .is_some_and(|domain_view| {
                            domain_view
                                .shared_device_provider_path()
                                .is_some_and(|provider| provider.is_root())
                        })
            })
            .map(|plan| plan.path)
            .collect();
        if !shared_boot_domains.is_empty() {
            info!(
                target: "boot",
                "shared-device execution domains: {} (provider=root)",
                shared_boot_domains.len()
            );
            for child in &shared_boot_domains {
                info!(
                    target: "boot",
                    "  {}  shared=root  scope={}",
                    child.as_str(),
                    scope_plan
                        .domain_scope(child)
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "-".to_string())
                );
            }
        }

        let dtb_bytes = reference_boot
            .as_ref()
            .and_then(|boot| boot.dtb.as_deref())
            .and_then(|path| std::fs::read(resolve_asset_path(manifest_dir, path)).ok());
        let timebase_hz = dtb_bytes
            .as_deref()
            .and_then(rhetsim_realizer::timebase_from_dtb)
            .unwrap_or(TIMEBASE_HZ);

        let interactive_console = interactive && !session_mode;
        let root_engine_interactive = interactive || session_mode;
        let root_capture = !root_engine_interactive;
        let console = console::prepare_console(
            parsed,
            interactive_console,
            root_capture,
            timebase_hz,
            &active_children,
            aux_uart_default.as_deref(),
        )?;

        let root_harts = view.units_of_kind("rhetsim-cpu-riscv").count();
        let shared_harts: usize = shared_boot_domains
            .iter()
            .filter_map(|path| DomainView::at(&expanded, path).ok())
            .map(|domain| domain.units_of_kind("rhetsim-cpu-riscv").count())
            .sum();
        let num_harts = root_harts + shared_harts;
        if num_harts == 0 {
            return Err(crate::cli::CliError::runtime(
                "boot requires at least one rhetsim-cpu-riscv unit",
            ));
        }
        if !shared_boot_domains.is_empty() && parsed.str("--big-core-firmware").is_some() {
            return Err(crate::cli::CliError::runtime(
                "shared-device domains declare their boot assets in [domains.boot]; remove --big-core-firmware",
            ));
        }
        let big_core_fw_path = parsed.str("--big-core-firmware");
        let has_aux_domain_firmware = shared_boot_domains.iter().any(|path| {
            DomainView::at(&expanded, path)
                .ok()
                .and_then(|domain| domain.boot().cloned())
                .is_some_and(|boot| boot.firmware.is_some() && boot.kernel.is_none())
        });
        let dtb_harts =
            dtb_bytes.as_deref().and_then(
                |bytes| match rhetsim_manifest::dtb::count_cpu_nodes_bytes(bytes) {
                    Ok(count) => Some(count),
                    Err(err) => {
                        warn!(target: "boot", "could not count CPUs in the DTB: {err}");
                        None
                    }
                },
            );
        if let Some(dtb_harts) = dtb_harts {
            if dtb_harts < num_harts {
                if big_core_fw_path.is_some() || has_aux_domain_firmware {
                    info!(
                        target: "boot",
                        "DTB describes {dtb_harts} CPUs; the other {} hart(s) run the big-core/domain firmware",
                        num_harts - dtb_harts
                    );
                } else {
                    return Err(crate::cli::CliError::runtime(format!(
                        "DTB describes {dtb_harts} CPUs but the manifest has {num_harts} harts; \
                         regenerate the DTB with `rhetsim-cli -machine ... -smp {num_harts} --dtb-out <file>` \
                         or fix the manifest"
                    )));
                }
            }
            if dtb_harts > num_harts {
                warn!(
                    target: "boot",
                    "DTB describes {dtb_harts} CPUs but the manifest has only {num_harts} harts; \
                     the guest may try to start missing harts"
                );
            }
        }
        let local_core_view = (big_core_fw_path.is_some() || !shared_boot_domains.is_empty())
            && (view
                .first_of_kind("rhetsim-intc-clint")
                .is_some_and(|unit| crate::cfg_bool(&unit.config, "local_core_view", false))
                || view
                    .first_of_kind("rhetsim-intc-plic")
                    .is_some_and(|unit| crate::cfg_bool(&unit.config, "local_core_view", false)));
        let big_core_addr = if parsed.flag("--big-core-addr") {
            parsed.addr_checked("--big-core-addr", 0x0020_0000u64)?
        } else {
            0x0020_0000u64
        };
        let big_core = match big_core_fw_path.as_deref() {
            Some(path) => {
                let data = std::fs::read(path).map_err(|error| {
                    crate::cli::CliError::runtime(format!(
                        "Failed to read big-core firmware '{path}': {error}"
                    ))
                })?;
                Some(BigCoreImage {
                    data,
                    addr: big_core_addr,
                })
            }
            None => None,
        };
        if big_core.is_some() && num_harts < 2 {
            return Err(crate::cli::CliError::runtime(
                "big-core firmware requires at least two harts",
            ));
        }

        let slot_actions = parse_slot_actions(parsed, timebase_hz, &slot_specs)?;
        let trace_jit_disabled = diag.trace_enabled(rhetsim_core::diag::TraceCategory::Exec)
            || diag.trace_enabled(rhetsim_core::diag::TraceCategory::Cpu);
        let no_jit = parsed.flag("--no-jit");
        let jit_disabled = trace_jit_disabled || no_jit;
        let no_init_early_stop = parsed.flag("--no-init-early-stop");

        let mttcg_active = mttcg.enabled
            && num_harts > 1
            && active_children.is_empty()
            && slot_specs.is_empty()
            && slot_actions.is_empty()
            && parsed.str("--aux-uart-log").is_none()
            && parsed.str("--uart-input").is_none()
            && parsed.str("--aux-uart-input").is_none()
            && parsed.str_all("--uart-input-at").is_empty()
            && parsed.str_all("--aux-uart-input-at").is_empty()
            && !trace_jit_disabled;
        if mttcg.enabled && !mttcg_active {
            let reason = if active_children.is_empty() {
                "requires fast-mode eligibility (at least two harts, no slots and no \
                 scripted UART input)"
            } else {
                "is unavailable with active child domains"
            };
            warn!(
                target: "boot",
                "MTTCG fast mode {reason}; using safe free-running mode"
            );
        }

        let requested_steps = if parsed.flag("--steps") {
            Some(parsed.num_checked("--steps", 100_000_000u64)?)
        } else {
            None
        };
        let max_steps = if interactive {
            u64::MAX
        } else {
            requested_steps.unwrap_or(100_000_000u64)
        };
        let early_stop_on_init = !interactive
            && !session_mode
            && !no_init_early_stop
            && console.child_stop_markers.is_empty();
        let sequence = reference_boot
            .as_ref()
            .map(|boot| boot.sequence.clone())
            .unwrap_or_default();
        let aux_console_enabled = parsed.str("--aux-uart-log").is_some();

        let prep = PreparedBoot {
            expanded,
            manifest_dir: manifest_dir.to_path_buf(),
            interactive,
            session_mode,
            root_engine_interactive,
            console,
            active_children,
            shared_boot_domains,
            mem_dumps,
            mem_bin_dumps,
            slot_actions,
            mttcg,
            mttcg_active,
            jit_disabled,
            big_core,
            local_core_view,
            max_steps,
            max_reboots,
            frame_limit,
            sequence,
            early_stop_on_init,
            aux_console_enabled,
        };
        Ok((prep, hooks))
    }
}

fn record_timeline_handle(
    handle: &Option<rhetsim_core::time::TimelineHandle>,
    time_ns: u64,
    kind: &str,
    detail: impl Into<String>,
) {
    if let Some(handle) = handle {
        if let Ok(mut timeline) = handle.lock() {
            timeline.record(time_ns, rhetsim_core::time::ClockDomain::Sim, kind, detail);
        }
    }
}

pub(crate) fn tail_has_marker_line(tail: &[u8], marker: &[u8]) -> bool {
    tail.split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r".as_slice()).unwrap_or(line) == marker)
}
