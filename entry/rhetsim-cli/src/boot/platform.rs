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
use crate::composition::adapters::em1::Em1Binding;
use crate::composition::catalog::catalog;
use crate::mttcg::{self, MttcgConfig, MttcgMode};
use crate::profiles::{self, BootHooks, ProfileDevice};
use crate::{
    clint_ticks_to_ns, dump_guest_memory, dump_guest_memory_bin, IDLE_BATCH_JUMP,
    IDLE_BATCH_ROUNDS, IDLE_HORIZON_TICKS, IDLE_SLICE_TICKS, INIT_OK_MARKER, TIMEBASE_HZ,
};
use rhetsim_component::{DomainPath, ExecutionScopeKind, ExecutionScopeState, ScopeId};
use rhetsim_control::{
    initialize_scope_power, BuiltPlatform, PlatformBootBackend, PlatformBootOps, PlatformHooks,
    RuntimeContext,
};
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::boot::BootProtocol;
use rhetsim_core::bus::timing_coordinator::{SharedTimingModel, TimingCoordinator};
use rhetsim_core::host::{ConsoleIo, HostMemory};
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_intc_clint::Clint;
use rhetsim_intc_plic::Plic;

use rhetsim_manifest::{BootDomainRole, DomainView, ExpandedManifest, ManifestDocument};
use rhetsim_misc_sifive_test::{ResetRequest, SiFiveTest};
use rhetsim_runtime::mttcg::MttcgTuning;
use rhetsim_runtime::{BootSequencer, FreeRunningScope, Scheduler};
use std::io::Write as IoWrite;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};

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
        let (document, em1) = crate::composition::adapters::em1::fold(manifest_dir, document)
            .map_err(|error| crate::cli::CliError::runtime(format!("EM-1 adapter: {error}")))?;
        let mut buffers = OutputBuffers {
            root: Vec::new(),
            children: Vec::new(),
        };
        if boot_services_required(&document, parsed) {
            let mut expanded =
                crate::expand_document(&document).map_err(crate::cli::CliError::runtime)?;
            crate::apply_boot_overrides(&mut expanded, parsed, manifest_dir)?;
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
                em1,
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
            attach_boot(&mut built, expanded, prep, &self.buffers, shared, timeline)?;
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
    let boot = match document {
        ManifestDocument::Author(manifest) => Some(&manifest.boot),
        ManifestDocument::Expanded(expanded) => expanded.root_boot(),
    };
    let route_platform = boot
        .is_some_and(|boot| boot.route == Some(rhetsim_manifest::manifest::BootRoute::Platform));
    if route_platform {
        return false;
    }
    boot.is_some_and(|boot| !boot.is_empty()) || parsed.str("--firmware").is_some()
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
        em1: Option<Em1Binding>,
        plan: &BootPlan<'_>,
    ) -> Result<(Self, Box<dyn BootHooks>), crate::cli::CliError> {
        let view = plan.root.clone();
        let root_boot = expanded.root_boot().cloned().unwrap_or_default();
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

        let dtb_bytes = root_boot
            .dtb
            .as_deref()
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

        let num_harts = view.units_of_kind("rhetsim-cpu-riscv").count();
        if num_harts == 0 {
            return Err(crate::cli::CliError::runtime(
                "boot requires at least one rhetsim-cpu-riscv unit",
            ));
        }

        if let Some(binding) = &em1 {
            info!(
                target: "boot",
                "EM-1 adapter: little={} big={} boundary={} big-core-firmware={} @ 0x{:08X}",
                binding.little,
                binding.big,
                binding.boundary_id,
                binding.big_firmware.display(),
                binding.big_addr
            );
        }
        let big_core_fw_path = parsed.str("--big-core-firmware").or_else(|| {
            em1.as_ref()
                .map(|binding| binding.big_firmware.display().to_string())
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
                if big_core_fw_path.is_some() {
                    info!(
                        target: "boot",
                        "DTB describes {dtb_harts} CPUs; the other {} hart(s) run the big-core firmware",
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
        let local_core_view = big_core_fw_path.is_some()
            && (view
                .first_of_kind("rhetsim-intc-clint")
                .is_some_and(|unit| crate::cfg_bool(&unit.config, "local_core_view", false))
                || view
                    .first_of_kind("rhetsim-intc-plic")
                    .is_some_and(|unit| crate::cfg_bool(&unit.config, "local_core_view", false)));
        let big_core_addr = if parsed.flag("--big-core-addr") {
            parsed.addr_checked("--big-core-addr", 0x0020_0000u64)?
        } else if let Some(binding) = &em1 {
            binding.big_addr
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
        let sequence = root_boot.sequence.clone();
        let aux_console_enabled = parsed.str("--aux-uart-log").is_some();
        let _ = &root_boot;

        let prep = PreparedBoot {
            expanded,
            manifest_dir: manifest_dir.to_path_buf(),
            interactive,
            session_mode,
            root_engine_interactive,
            console,
            active_children,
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

/// Console writer that tees engine-drained UART bytes into the platform
/// output buffers and the configured log/stdout sink.
struct ChildSink {
    index: usize,
    child_sink: Option<SharedSink>,
    root_sink: SharedSink,
}

struct SinkWriter {
    buffers: Arc<Mutex<OutputBuffers>>,
    target: SharedSink,
    child: Option<ChildSink>,
}

impl SinkWriter {
    fn root(buffers: Arc<Mutex<OutputBuffers>>, target: SharedSink) -> Self {
        Self {
            buffers,
            target,
            child: None,
        }
    }

    fn child(
        buffers: Arc<Mutex<OutputBuffers>>,
        index: usize,
        child_sink: SharedSink,
        root_sink: SharedSink,
    ) -> Self {
        Self {
            buffers,
            target: Arc::clone(&child_sink),
            child: Some(ChildSink {
                index,
                child_sink: Some(child_sink),
                root_sink,
            }),
        }
    }
}

impl IoWrite for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut wrote_child_log = false;
        {
            let mut target = self.target.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(writer) = target.as_mut() {
                writer.write_all(buf)?;
                let _ = writer.flush();
                wrote_child_log = true;
            }
        }
        let mut mirror_root = false;
        if let Some(child) = &self.child {
            // A child without --child-uart-log shares the primary sink so its
            // console output is visible (boot-sequence SCP output).
            let has_log = child
                .child_sink
                .as_ref()
                .is_some_and(|sink| sink.lock().map(|slot| slot.is_some()).unwrap_or(false));
            if !has_log {
                let mut root = child.root_sink.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(writer) = root.as_mut() {
                    let _ = writer.write_all(buf);
                    let _ = writer.flush();
                }
                mirror_root = true;
            }
            if let Ok(mut buffers) = self.buffers.lock() {
                if let Some(bytes) = buffers.children.get_mut(child.index) {
                    bytes.extend_from_slice(buf);
                }
                if mirror_root {
                    buffers.root.extend_from_slice(buf);
                }
            }
            let _ = wrote_child_log;
        } else if let Ok(mut buffers) = self.buffers.lock() {
            buffers.root.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Ok(mut target) = self.target.lock() {
            if let Some(writer) = target.as_mut() {
                writer.flush()?;
            }
        }
        Ok(())
    }
}

fn domain_desc<'a>(
    expanded: &'a ExpandedManifest,
    path: &DomainPath,
) -> Option<&'a rhetsim_manifest::DomainDesc> {
    if path.is_root() {
        expanded.root()
    } else {
        let leaf = path.as_str().rsplit('.').next().unwrap_or(path.as_str());
        expanded.domains.iter().find(|domain| domain.id == leaf)
    }
}

fn cpu_unit_ids(expanded: &ExpandedManifest, path: &DomainPath) -> Vec<UnitId> {
    domain_desc(expanded, path)
        .map(|domain| {
            domain
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
                .map(|unit| path.qualify(&unit.id))
                .collect()
        })
        .unwrap_or_default()
}

fn remove_unit_from_built(built: &mut BuiltPlatform, ids: &[UnitId]) {
    built
        .exec_units
        .retain(|(id, _, _)| !ids.iter().any(|unit_id| unit_id.as_str() == id));
    for scope in &mut built.scopes {
        scope.units.retain(|unit| {
            unit.lock()
                .map(|guard| !ids.iter().any(|unit_id| unit_id == guard.id()))
                .unwrap_or(true)
        });
    }
}

fn take_cpus(
    built: &mut BuiltPlatform,
    path: &DomainPath,
    ids: &[UnitId],
) -> Result<Vec<rhetsim_cpu_riscv::RiscvCpu>, String> {
    let domain = built
        .platform
        .domain_mut(path)
        .ok_or_else(|| format!("domain '{}' is missing after realization", path.as_str()))?;
    let mut cpus = Vec::with_capacity(ids.len());
    for id in ids {
        let unit = domain
            .units
            .take(id)
            .ok_or_else(|| format!("CPU unit '{}' is missing after realization", id.as_str()))?;
        let any = unit
            .into_any()
            .ok_or_else(|| format!("CPU unit '{}' cannot be extracted", id.as_str()))?;
        let cpu = *any
            .downcast::<rhetsim_cpu_riscv::RiscvCpu>()
            .map_err(|_| format!("CPU unit '{}' has an unexpected type", id.as_str()))?;
        cpus.push(cpu);
    }
    Ok(cpus)
}

fn primary_console_for(
    domain: &rhetsim_realizer::DomainRuntime,
    expanded: &ExpandedManifest,
    path: &DomainPath,
) -> Option<Arc<dyn ConsoleIo>> {
    if let Some(desc) = domain_desc(expanded, path) {
        for unit in &desc.units {
            let id = path.qualify(&unit.id);
            if let Some(handle) = domain.units.get(&id) {
                if let Ok(guard) = handle.lock() {
                    if let Some(console) = guard.console_io() {
                        return Some(console);
                    }
                }
            }
        }
    }
    crate::boot::find_console(domain, None)
}

fn console_by_id(
    domain: &rhetsim_realizer::DomainRuntime,
    id: &UnitId,
) -> Option<Arc<dyn ConsoleIo>> {
    let unit = domain.units.get(id)?;
    let guard = unit.lock().ok()?;
    guard.console_io()
}

fn primary_irq_sink(
    root: &rhetsim_realizer::DomainRuntime,
    view: &DomainView<'_>,
) -> Option<Arc<dyn rhetsim_core::irq::IrqSink>> {
    for bus in view.buses() {
        if let rhetsim_manifest::BusDesc::Irq { connections, .. } = bus {
            for connection in connections {
                let id = UnitId::new(connection.to.clone());
                if let Some(unit) = root.units.get(&id) {
                    if let Ok(guard) = unit.lock() {
                        if let Some(sink) = guard.as_irq_sink() {
                            return Some(sink);
                        }
                    }
                }
            }
        }
    }
    None
}

fn find_pci_host(
    root: &rhetsim_realizer::DomainRuntime,
) -> Option<Arc<Mutex<rhetsim_pci::PciHost>>> {
    for id in root.units.all_ids() {
        let unit = root.units.get(&id)?;
        let guard = unit.lock().ok()?;
        let Some(handle) = guard.shared_handle() else {
            continue;
        };
        if let Ok(host) = handle.downcast::<Mutex<rhetsim_pci::PciHost>>() {
            return Some(host);
        }
    }
    None
}

fn unit_has_metric(unit: &Arc<Mutex<Box<dyn Unit>>>, name: &str) -> bool {
    let Ok(guard) = unit.lock() else {
        return false;
    };
    guard
        .metrics_source()
        .is_some_and(|source| source.metric_descs().iter().any(|desc| desc.name == name))
}

fn unit_metric(unit: &Arc<Mutex<Box<dyn Unit>>>, name: &str) -> u64 {
    let Ok(guard) = unit.lock() else {
        return 0;
    };
    guard
        .metrics_source()
        .and_then(|source| rhetsim_core::metrics::sample(&source.sample_metrics(), name))
        .unwrap_or(0)
}

fn sum_unit_metric(units: &[Arc<Mutex<Box<dyn Unit>>>], name: &str) -> u64 {
    units
        .iter()
        .map(|unit| unit_metric(unit, name))
        .fold(0u64, u64::saturating_add)
}

fn first_unit_metric(units: &[Arc<Mutex<Box<dyn Unit>>>], name: &str) -> u64 {
    units
        .iter()
        .map(|unit| unit_metric(unit, name))
        .find(|value| *value != 0)
        .unwrap_or(0)
}

fn profile_jobs(devices: &[ProfileDevice], key: &str) -> u64 {
    devices
        .iter()
        .find(|device| device.key() == key)
        .map(ProfileDevice::jobs)
        .unwrap_or(0)
}

fn view_unit_config(view: &DomainView<'_>, id: &UnitId) -> serde_json::Value {
    view.units()
        .iter()
        .find(|unit| unit.id == id.as_str())
        .map(|unit| unit.config.clone())
        .unwrap_or(serde_json::Value::Null)
}

#[allow(clippy::too_many_arguments)]
fn attach_boot(
    built: &mut BuiltPlatform,
    expanded: &ExpandedManifest,
    prep: &Arc<PreparedBoot>,
    buffers: &Arc<Mutex<OutputBuffers>>,
    shared: &Arc<Mutex<BootShared>>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> Result<(), String> {
    let root_path = DomainPath::root();
    let root_view = DomainView::root(expanded).map_err(|error| error.to_string())?;
    let root_scope = built
        .platform
        .root()
        .execution
        .scope
        .ok_or_else(|| "root domain has no execution scope".to_string())?;

    if let Ok(mut shared) = shared.lock() {
        shared.hooks.begin_boot();
        shared.timeline = timeline.clone();
    }

    let root_domain = built.platform.root();
    let clint: Arc<Clint> = find_shared(root_domain)
        .ok_or_else(|| "root machine requires a RISC-V CLINT unit".to_string())?;
    let plic: Arc<Plic> = find_shared(root_domain)
        .ok_or_else(|| "root machine requires a RISC-V PLIC unit".to_string())?;
    let finisher: Option<Arc<SiFiveTest>> = find_shared(root_domain);
    let root_uart = primary_console_for(root_domain, expanded, &root_path)
        .ok_or_else(|| "root domain has no console-capable unit".to_string())?;
    root_uart.set_console(prep.interactive && !prep.session_mode);
    if let Ok(mut slot) = prep.console.uart_slot.lock() {
        *slot = Some(Arc::clone(&root_uart));
    }

    let aux_uart: Option<Arc<dyn ConsoleIo>> = if prep.aux_console_enabled {
        let id = prep.console.aux_uart_id.as_str();
        if id.is_empty() {
            None
        } else {
            let console = console_by_id(root_domain, &UnitId::new(id)).ok_or_else(|| {
                format!("auxiliary console unit '{id}' is missing or exposes no console")
            })?;
            if let Ok(mut slot) = prep.console.aux_uart_slot.lock() {
                *slot = Some(Arc::clone(&console));
            }
            let base = root_view.target_base(id).unwrap_or(0);
            info!(target: "boot", "  AUX UART @ 0x{:08X}  ({})", base, id);
            Some(console)
        }
    } else {
        None
    };

    let root_stop = Arc::new(AtomicBool::new(false));
    if let Some(finisher) = &finisher {
        finisher.reset_state();
        finisher.set_stop(Arc::clone(&root_stop));
    }
    if prep.interactive && !prep.session_mode {
        if let Ok(mut slot) = prep.console.stop_slot.lock() {
            *slot = Arc::clone(&root_stop);
        }
    }

    if let Some(limit) = prep.frame_limit {
        for id in root_domain.units.all_ids() {
            if let Some(unit) = root_domain.units.get(&id) {
                if let Ok(guard) = unit.lock() {
                    if let Some(limit_sink) = guard.boot_limit() {
                        limit_sink.set_limit(limit);
                    }
                }
            }
        }
    }

    // Metrics, component profile hooks and timing models.
    let mut metrics_units = Vec::new();
    let mut profile_devices: Vec<ProfileDevice> = Vec::new();
    type TimedUnit = (UnitId, &'static str, Arc<Mutex<Box<dyn Unit>>>);
    let mut timed_units: Vec<TimedUnit> = Vec::new();
    let mut unit_ids: Vec<UnitId> = root_view
        .units()
        .iter()
        .map(|unit| UnitId::new(unit.id.clone()))
        .collect();
    for id in root_domain.units.all_ids() {
        if !unit_ids.contains(&id) {
            unit_ids.push(id);
        }
    }
    for id in unit_ids {
        let Some(handle) = root_domain.units.get(&id) else {
            continue;
        };
        let (has_metrics, timed, unit_kind) = {
            let mut guard = handle
                .lock()
                .map_err(|_| "unit registry mutex poisoned".to_string())?;
            let has_metrics = guard.metrics_source().is_some();
            let timed = guard
                .timing_model()
                .map(|model| model.timing_kind() != TimingKind::Untimed)
                .unwrap_or(false);
            (has_metrics, timed, guard.kind())
        };
        if has_metrics {
            metrics_units.push(Arc::clone(&handle));
        }
        if timed {
            timed_units.push((id.clone(), unit_kind, Arc::clone(&handle)));
        }
        let config = view_unit_config(&root_view, &id);
        if let Some(device) = ProfileDevice::from_unit(Arc::clone(&handle), &config) {
            if !profile_devices
                .iter()
                .any(|existing| existing.key() == device.key())
            {
                let base = root_view.target_base(id.as_str()).unwrap_or(0);
                let irq = root_view.irq_number(id.as_str()).unwrap_or(0);
                info!(
                    target: "boot",
                    "  {:<8}@ 0x{:08X}  (IRQ {}, model={})",
                    device.label(),
                    base,
                    irq,
                    device.model()
                );
                profile_devices.push(device);
            }
        }
    }
    let timing = Arc::new(TimingCoordinator::new("boot-timing"));
    for (id, kind, handle) in timed_units {
        timing
            .add_model(
                id,
                kind,
                Arc::new(crate::UnitTimingModel::new(handle)) as Arc<dyn SharedTimingModel>,
            )
            .map_err(|error| format!("cannot register timing for {kind}: {error}"))?;
    }

    // PCI host IRQ routing (shared with the hotplug slot controller).
    if let Some(host) = find_pci_host(root_domain) {
        if let Some(sink) = primary_irq_sink(root_domain, &root_view) {
            let mut host_guard = host
                .lock()
                .map_err(|_| "PCI host bridge lock poisoned".to_string())?;
            host_guard.set_endpoint_irq_sink(Arc::clone(&sink));
            let irq_base = crate::PCI_INTX_IRQ_BASE;
            let lines = crate::PCI_INTX_LINES_PER_PORT;
            host_guard.set_root_port_irq_handler(Box::new(move |gsi: u8, level: bool| {
                let port = u32::from(gsi.saturating_sub(rhetsim_pci::ROOT_PORT_GSI_BASE));
                let irq = irq_base + port * lines + 1;
                let _ = if level {
                    sink.raise(irq)
                } else {
                    sink.lower(irq)
                };
            }));
        }
    }

    let poll_units: Vec<Arc<Mutex<Box<dyn Unit>>>> = root_domain
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| root_domain.units.get(&id))
        .filter(|unit| {
            unit.lock()
                .map(|guard| guard.needs_host_poll())
                .unwrap_or(false)
        })
        .collect();

    let root_dram_base = rhetsim_manifest::boot_plan::domain_dram(&root_view).0;
    let root_dram_host = root_domain
        .host_memory
        .values()
        .find(|host| host.base() == root_dram_base)
        .or_else(|| root_domain.host_memory.values().next())
        .cloned()
        .ok_or_else(|| "root domain has no host memory target".to_string())?;
    {
        let mut shared = shared.lock().unwrap_or_else(|error| error.into_inner());
        shared.dump_dram = Some(Arc::clone(&root_dram_host));
        shared.dump_base = root_dram_host.base();
    }

    // Extract root CPUs into free-running harts.
    let root_ids = cpu_unit_ids(expanded, &root_path);
    remove_unit_from_built(built, &root_ids);
    let mut root_cpus = take_cpus(built, &root_path, &root_ids)?;
    if prep.jit_disabled {
        for cpu in &mut root_cpus {
            cpu.set_jit_enabled(false);
        }
    }
    let mut mttcg_mode = if prep.mttcg_active {
        prep.mttcg.effective_mode(!prep.jit_disabled)
    } else {
        MttcgMode::Safe
    };
    if prep.mttcg_active && mttcg_mode == MttcgMode::Fast && !cfg!(target_arch = "x86_64") {
        warn!(
            target: "boot",
            "MTTCG fast mode is only validated on x86-64; using safe mode"
        );
        mttcg_mode = MttcgMode::Safe;
    }
    let root_multi = root_cpus.len() > 1;
    let mut use_direct = if root_multi {
        prep.mttcg_active && mttcg_mode == MttcgMode::Fast
    } else {
        true
    };
    if root_multi && prep.mttcg_active && mttcg_mode == MttcgMode::Fast {
        match root_dram_host.enable_mttcg_raw() {
            Some(dm) => info!(
                target: "boot",
                "MTTCG fast mode: raw DRAM at 0x{:08X} ({} MiB)",
                dm.base(),
                dm.size() / (1024 * 1024)
            ),
            None => {
                warn!(
                    target: "boot",
                    "DRAM buffer is not 8-byte aligned; falling back to MTTCG safe mode"
                );
                mttcg_mode = MttcgMode::Safe;
                use_direct = false;
            }
        }
    }
    if use_direct {
        let (ptr, base, size) = root_dram_host.host_info();
        for cpu in &mut root_cpus {
            cpu.set_dram_direct(ptr, base, size);
        }
    }
    if let Some(big) = &prep.big_core {
        if root_cpus.len() < 2 {
            return Err("big-core firmware requires at least two harts".to_string());
        }
        let loaded = crate::load_image(
            &mut root_cpus[0],
            &big.data,
            big.addr,
            root_dram_base,
            "Big core",
        )
        .map_err(|error| error.to_string())?;
        let big_entry = loaded.entry.unwrap_or(big.addr);
        for (hart, cpu) in root_cpus.iter_mut().enumerate() {
            if prep.local_core_view {
                cpu.set_hartid(0);
                cpu.set_reg(10, 0);
            }
            if hart > 0 {
                cpu.set_reg(11, 0);
                cpu.set_pc(big_entry);
            }
        }
        info!(
            target: "boot",
            "  Big core  0x{:08X} (harts 1..{})",
            big_entry,
            root_cpus.len()
        );
    } else if prep.local_core_view {
        for cpu in &mut root_cpus {
            cpu.set_hartid(0);
            cpu.set_reg(10, 0);
        }
    }
    info!(
        target: "boot",
        "  {} hart(s) wired; entry set at realize",
        root_cpus.len()
    );

    let root_config = MttcgConfig {
        enabled: prep.mttcg_active || root_multi,
        mode: Some(mttcg_mode),
        clock: prep.mttcg.clock,
        slice: prep.mttcg.slice,
    };
    let root_engine_interactive = prep.root_engine_interactive;
    let (harts, platform) = mttcg::prepare_harts_and_platform(
        &mut root_cpus,
        Arc::clone(&clint),
        Arc::clone(&plic),
        Arc::clone(&root_uart),
    );
    let poll_io: Option<Box<dyn Fn() + Send + Sync>> = if poll_units.is_empty() {
        None
    } else {
        let units = poll_units;
        Some(Box::new(move || {
            for unit in &units {
                if let Ok(guard) = unit.lock() {
                    guard.poll_host();
                }
            }
        }))
    };
    let ns_per_tick = 1_000_000_000 / TIMEBASE_HZ;
    let device_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let device_poll = {
        let timing = Arc::clone(&timing);
        let clint = Arc::clone(&clint);
        let slot = Arc::clone(&device_error);
        let stop = Arc::clone(&root_stop);
        move || {
            if let Err(error) = timing.advance_ticks(clint.mtime(), ns_per_tick) {
                if let Ok(mut error_slot) = slot.lock() {
                    if error_slot.is_none() {
                        *error_slot = Some(format!("timing advance failed: {error}"));
                    }
                }
                stop.store(true, Ordering::Release);
            }
        }
    };
    let hook_deadline = Arc::new(AtomicU64::new(u64::MAX));
    let device_next = {
        let timing = Arc::clone(&timing);
        let hook_deadline = Arc::clone(&hook_deadline);
        move || {
            let timing_tick = timing
                .next_event_ns()
                .map(|ns| ns.div_ceil(ns_per_tick))
                .unwrap_or(u64::MAX);
            let hook_tick = hook_deadline.load(Ordering::Acquire);
            let next = timing_tick.min(hook_tick);
            (next != u64::MAX).then_some(next)
        }
    };
    let console_out: Option<Box<dyn IoWrite + Send>> = if root_engine_interactive {
        None
    } else {
        Some(Box::new(SinkWriter::root(
            Arc::clone(buffers),
            Arc::clone(&prep.console.root_sink),
        )))
    };
    let root_spec = FreeRunningScope {
        harts,
        platform,
        config: root_config,
        mode: mttcg_mode,
        tuning: MttcgTuning {
            timebase_hz: TIMEBASE_HZ,
            idle_slice_ticks: IDLE_SLICE_TICKS,
            idle_batch_jump: IDLE_BATCH_JUMP,
            idle_horizon_ticks: IDLE_HORIZON_TICKS,
            idle_batch_rounds: IDLE_BATCH_ROUNDS,
            init_marker: INIT_OK_MARKER.to_vec(),
            early_stop_on_init: prep.early_stop_on_init,
        },
        stop: Arc::clone(&root_stop),
        max_steps: prep.max_steps,
        interactive: root_engine_interactive,
        console_out,
        all_output: Vec::new(),
        poll_io,
        device_poll: Some(Box::new(device_poll)),
        device_next_event: Some(Box::new(device_next)),
        timeline: timeline.clone(),
        last_stats: None,
    };
    built.free_running.push((root_scope, root_spec));

    // Active child domains: extract CPUs, build per-domain platforms/scopes.
    let mut child_scopes = Vec::new();
    let mut child_uarts = Vec::new();
    let mut child_clints = Vec::new();
    for (index, child_path) in prep.active_children.iter().enumerate() {
        let child_domain = built.platform.domain(child_path).ok_or_else(|| {
            format!(
                "active child '{}' is missing after realization",
                child_path.as_str()
            )
        })?;
        let child_scope = child_domain.execution.scope.ok_or_else(|| {
            format!(
                "active child '{}' has no execution scope",
                child_path.as_str()
            )
        })?;
        let child_clint: Arc<Clint> = find_shared(child_domain)
            .ok_or_else(|| format!("child '{}' has no CLINT", child_path.as_str()))?;
        let child_plic: Arc<Plic> = find_shared(child_domain)
            .ok_or_else(|| format!("child '{}' has no PLIC", child_path.as_str()))?;
        let child_uart = crate::boot::find_console(child_domain, None)
            .ok_or_else(|| format!("child '{}' has no console UART", child_path.as_str()))?;
        let child_view = DomainView::at(expanded, child_path).map_err(|error| error.to_string())?;
        let (child_dram_base, child_dram_size) =
            rhetsim_manifest::boot_plan::domain_dram(&child_view);
        let child_dram_host = child_domain
            .host_memory
            .values()
            .find(|host| host.base() == child_dram_base && host.size() == child_dram_size)
            .or_else(|| child_domain.host_memory.values().next())
            .cloned()
            .ok_or_else(|| format!("child '{}' has no host memory", child_path.as_str()))?;
        let power_state = built
            .platform
            .power_state(child_path)
            .unwrap_or(rhetsim_component::DomainPowerState::On);
        let child_ids = cpu_unit_ids(expanded, child_path);
        remove_unit_from_built(built, &child_ids);
        let mut child_cpus = take_cpus(built, child_path, &child_ids)?;
        if child_cpus.is_empty() {
            return Err(format!("child '{}' has no CPU", child_path.as_str()));
        }
        if prep.jit_disabled {
            for cpu in &mut child_cpus {
                cpu.set_jit_enabled(false);
            }
        }
        let child_multi = child_cpus.len() > 1;
        if !child_multi {
            let (ptr, base, size) = child_dram_host.host_info();
            for cpu in &mut child_cpus {
                cpu.set_dram_direct(ptr, base, size);
            }
        }
        let boot_desc = child_view.boot().cloned().unwrap_or_default();
        let is_linux = boot_desc.kernel.is_some();
        info!(
            target: "boot",
            "active child '{}' entry 0x{:08X} in scope {} ({}, dtb={})",
            child_path.as_str(),
            child_cpus[0].pc(),
            child_scope,
            if is_linux { "linux" } else { "bare-metal" },
            if !is_linux {
                "none"
            } else if boot_desc.dtb.is_some() {
                "manifest"
            } else {
                "generated"
            }
        );
        info!(
            target: "boot",
            "active child '{}' power={} scope={} machine={}",
            child_path.as_str(),
            power_state.name(),
            child_scope,
            if matches!(
                power_state,
                rhetsim_component::DomainPowerState::On
                    | rhetsim_component::DomainPowerState::Suspended
            ) {
                "built"
            } else {
                "none"
            }
        );
        let child_config = MttcgConfig {
            enabled: child_multi,
            mode: Some(MttcgMode::Safe),
            clock: prep.mttcg.clock,
            slice: prep.mttcg.slice,
        };
        child_clints.push(Arc::clone(&child_clint));
        let (child_harts, child_platform) = mttcg::prepare_harts_and_platform(
            &mut child_cpus,
            child_clint,
            child_plic,
            Arc::clone(&child_uart),
        );
        let child_console_out: Option<Box<dyn IoWrite + Send>> = Some(Box::new(SinkWriter::child(
            Arc::clone(buffers),
            index,
            Arc::clone(&prep.console.child_sinks[index]),
            Arc::clone(&prep.console.root_sink),
        )));
        let child_spec = FreeRunningScope {
            harts: child_harts,
            platform: child_platform,
            config: child_config,
            mode: MttcgMode::Safe,
            tuning: MttcgTuning {
                timebase_hz: TIMEBASE_HZ,
                idle_slice_ticks: IDLE_SLICE_TICKS,
                idle_batch_jump: IDLE_BATCH_JUMP,
                idle_horizon_ticks: IDLE_HORIZON_TICKS,
                idle_batch_rounds: IDLE_BATCH_ROUNDS,
                init_marker: Vec::new(),
                early_stop_on_init: false,
            },
            stop: Arc::clone(&root_stop),
            max_steps: u64::MAX,
            // Children always drain their UART into their sink/buffers, even
            // when the root console runs interactively on the terminal.
            interactive: false,
            console_out: child_console_out,
            all_output: Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: timeline.clone(),
            last_stats: None,
        };
        built.free_running.push((child_scope, child_spec));
        child_scopes.push(child_scope);
        child_uarts.push(child_uart);
    }

    let hooks = BootPlatformHooks {
        prep: Arc::clone(prep),
        shared: Arc::clone(shared),
        buffers: Arc::clone(buffers),
        root_scope,
        child_scopes,
        hook_deadline,
        child_halted_logged: vec![false; prep.active_children.len()],
        root_stop,
        root_uart,
        aux_uart,
        child_uarts,
        child_clints,
        clint,
        finisher,
        timing,
        metrics_units,
        profile_devices,
        dump_dram: Some(root_dram_host),
        dump_base: root_dram_base,
        slots_next_action: 0,
        uart_input_sent: false,
        aux_input_sent: false,
        timed_uart_sent: vec![false; prep.console.timed_uart_inputs.len()],
        timed_aux_sent: vec![false; prep.console.timed_aux_inputs.len()],
        child_input_sent: vec![false; prep.console.child_uart_inputs.len()],
        child_scans: vec![0; prep.active_children.len()],
        dump_done: false,
        device_error,
    };
    built.hooks = Some(Box::new(hooks));
    Ok(())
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

struct BootDomainOps {
    expanded: Arc<ExpandedManifest>,
    manifest_dir: PathBuf,
}

impl BootDomainOps {
    fn reset_domain(
        &self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
        reload_assets: bool,
    ) -> Result<(), String> {
        if domain.is_root() {
            // Root domains start fresh from realization; a boot-sequence
            // reset only clears scopes/boundaries through the platform.
            return Ok(());
        }
        let scope = built
            .platform
            .domain(domain)
            .and_then(|runtime| runtime.execution.scope)
            .ok_or_else(|| format!("active child '{}' has no execution scope", domain.as_str()))?;
        if scheduler.has_lifecycle(scope) {
            return Ok(());
        }
        // Reset all non-CPU, non-boundary-view devices of the child domain.
        let ids: Vec<UnitId> = built
            .platform
            .domain(domain)
            .map(|runtime| runtime.units.all_ids())
            .unwrap_or_default();
        if let Some(runtime) = built.platform.domain_mut(domain) {
            for id in ids {
                let Some(unit) = runtime.units.get(&id) else {
                    continue;
                };
                let mut guard = unit
                    .lock()
                    .map_err(|_| "child unit lock poisoned".to_string())?;
                if guard.kind() == "rhetsim-boundary-channel-view" {
                    continue;
                }
                guard
                    .reset()
                    .map_err(|error| format!("reset '{}': {error}", id.as_str()))?;
            }
        }
        let (context, boot_kind) = if reload_assets {
            let view = DomainView::at(&self.expanded, domain).map_err(|error| error.to_string())?;
            let boot = view
                .boot()
                .cloned()
                .ok_or_else(|| format!("child '{}' has no [domains.boot]", domain.as_str()))?;
            let (dram_base, _) = rhetsim_manifest::boot_plan::domain_dram(&view);
            let kind = (boot.kernel.is_some(), boot.dtb.is_some());
            let context = rhetsim_realizer::prepare_boot_context(
                &self.expanded,
                domain,
                &boot,
                &self.manifest_dir,
                dram_base,
                &[],
            )
            .map_err(|error| error.to_string())?;
            (Some(context), Some(kind))
        } else {
            (None, None)
        };
        let spec = scheduler
            .free_running_scope_mut(scope)
            .ok_or_else(|| format!("child '{}' has no free-running scope", domain.as_str()))?;
        let harts = std::mem::take(&mut spec.harts);
        let mut cpus: Vec<mttcg::RiscvMttcgHart> = harts
            .into_iter()
            .map(|hart| -> Result<mttcg::RiscvMttcgHart, String> {
                let any = hart.into_any();
                let wrapper = any
                    .downcast::<mttcg::RiscvMttcgHart>()
                    .map_err(|_| "free-running hart is not RISC-V".to_string())?;
                Ok(*wrapper)
            })
            .collect::<Result<Vec<_>, String>>()?;
        for (hart_index, wrapper) in cpus.iter_mut().enumerate() {
            let cpu = &mut wrapper.cpu;
            <rhetsim_cpu_riscv::RiscvCpu as Unit>::reset(cpu)
                .map_err(|error| format!("child CPU reset: {error}"))?;
            if let Some(ctx) = &context {
                cpu.prepare_boot(ctx)
                    .map_err(|error| format!("child boot preparation: {error}"))?;
                cpu.set_hartid(hart_index as u64);
                cpu.apply_boot_handoff(hart_index as u32);
            }
        }
        if let Some((linux, explicit_dtb)) = boot_kind {
            let entry = cpus.first().map(|wrapper| wrapper.cpu.pc()).unwrap_or(0);
            info!(
                target: "boot",
                "active child '{}' entry 0x{:08X} in scope {} ({}, dtb={})",
                domain.as_str(),
                entry,
                scope,
                if linux { "linux" } else { "bare-metal" },
                if !linux {
                    "none"
                } else if explicit_dtb {
                    "manifest"
                } else {
                    "generated"
                }
            );
        }
        spec.harts = cpus
            .into_iter()
            .map(|wrapper| Box::new(wrapper) as Box<dyn rhetsim_core::backend::mttcg::MttcgHart>)
            .collect();
        Ok(())
    }
}

impl PlatformBootOps for BootDomainOps {
    fn cold_boot(
        &mut self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
    ) -> Result<(), String> {
        self.reset_domain(domain, built, scheduler, true)
    }

    fn power_off_domain(
        &mut self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
    ) -> Result<(), String> {
        self.reset_domain(domain, built, scheduler, false)
    }
}

impl BootPlatformHooks {
    fn take_device_error(&self) -> Option<String> {
        self.device_error
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    fn scan_child_stop_markers(&mut self) {
        if self.prep.console.child_stop_markers.is_empty() {
            return;
        }
        let Ok(buffers) = self.buffers.lock() else {
            return;
        };
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let child_count = buffers.children.len();
        for child in 0..child_count {
            let end = buffers.children[child].len();
            let start = self.child_scans[child].min(end);
            if start == end {
                continue;
            }
            let chunk = buffers.children[child][start..end].to_vec();
            self.child_scans[child] = end;
            if let Some(tail) = shared.child_tails.get_mut(child) {
                tail.extend_from_slice(&chunk);
            }
        }
        for (marker_index, (child, marker)) in
            self.prep.console.child_stop_markers.iter().enumerate()
        {
            if shared
                .child_marker_seen
                .get(marker_index)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            let seen = shared
                .child_tails
                .get(*child)
                .is_some_and(|tail| tail_has_marker_line(tail, marker));
            if seen {
                shared.child_marker_seen[marker_index] = true;
                info!(
                    target: "boot",
                    "child '{}' marker '{}' reached",
                    self.prep
                        .active_children
                        .get(*child)
                        .map(|path| path.as_str())
                        .unwrap_or("?"),
                    String::from_utf8_lossy(marker)
                );
            }
        }
        let tail_len = self
            .prep
            .console
            .child_stop_markers
            .iter()
            .map(|(_, marker)| marker.len())
            .max()
            .unwrap_or(0)
            .max(64);
        for tail in &mut shared.child_tails {
            if tail.len() > tail_len {
                let excess = tail.len() - tail_len;
                tail.drain(..excess);
            }
        }
        if !shared.child_stop_completed
            && !shared.child_marker_seen.is_empty()
            && shared.child_marker_seen.iter().all(|seen| *seen)
        {
            shared.child_stop_completed = true;
            info!(target: "boot", "child stop marker(s) reached; stopping");
            self.root_stop.store(true, Ordering::Release);
        }
    }

    fn log_halted_children(&mut self, scheduler: &Scheduler) {
        for (index, scope) in self.child_scopes.iter().enumerate() {
            if self
                .child_halted_logged
                .get(index)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            let Some(spec) = scheduler.free_running_scope(*scope) else {
                continue;
            };
            if spec.harts.is_empty() || !spec.harts.iter().all(|hart| hart.is_halted()) {
                continue;
            }
            if let Some(flag) = self.child_halted_logged.get_mut(index) {
                *flag = true;
            }
            let steps: u64 = spec.harts.iter().map(|hart| hart.insn_count()).sum();
            let path = self
                .prep
                .active_children
                .get(index)
                .map(|path| path.as_str())
                .unwrap_or("?");
            info!(target: "boot", "child {} halted (steps={})", path, steps);
        }
    }

    /// Publish the earliest pending scripted input, slot action or dump tick so
    /// the free-running root engine returns from idle at that deadline.
    fn refresh_hook_deadline(&self) {
        let mut next = u64::MAX;
        let console = &self.prep.console;
        if console.uart_input.is_some() && !self.uart_input_sent {
            next = next.min(console.uart_input_at);
        }
        if self.aux_uart.is_some() && console.aux_uart_input.is_some() && !self.aux_input_sent {
            next = next.min(console.aux_input_at);
        }
        for (index, (at, _)) in console.timed_uart_inputs.iter().enumerate() {
            if !self.timed_uart_sent.get(index).copied().unwrap_or(false) {
                next = next.min(*at);
            }
        }
        if self.aux_uart.is_some() {
            for (index, (at, _)) in console.timed_aux_inputs.iter().enumerate() {
                if !self.timed_aux_sent.get(index).copied().unwrap_or(false) {
                    next = next.min(*at);
                }
            }
        }
        if let Some(action) = self.prep.slot_actions.get(self.slots_next_action) {
            next = next.min(action.at_ticks);
        }
        if !self.dump_done && self.dump_dram.is_some() {
            if let Some(at) = console.dump_at_ticks {
                next = next.min(at);
            }
        }
        self.hook_deadline.store(next, Ordering::Release);
    }
}

impl PlatformHooks for BootPlatformHooks {
    fn start(&mut self, ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        let has_sequence = !self.prep.sequence.is_empty();
        initialize_scope_power(ctx.built, ctx.scheduler, has_sequence)?;
        if has_sequence {
            let mut ops = BootDomainOps {
                expanded: Arc::clone(&self.prep.expanded),
                manifest_dir: self.prep.manifest_dir.clone(),
            };
            let mut backend = PlatformBootBackend {
                built: ctx.built,
                scheduler: ctx.scheduler,
                ops: &mut ops,
                root_released: false,
            };
            BootSequencer::run(&mut backend, &self.prep.sequence)
                .map_err(|error| format!("boot sequence: {error}"))?;
            let released = backend.root_released;
            info!(
                target: "boot",
                "boot sequence: {} step(s) complete (root_released={})",
                self.prep.sequence.len(),
                released
            );
        }
        // Root execution starts only after the boot sequence completes.
        let root_path = DomainPath::root();
        let root_scope = self.root_scope;
        let root_power = ctx
            .built
            .platform
            .power_state(&root_path)
            .unwrap_or(rhetsim_component::DomainPowerState::On);
        let root_allowed =
            !has_sequence || matches!(root_power, rhetsim_component::DomainPowerState::On);
        if root_allowed {
            if ctx
                .built
                .platform
                .scope(root_scope)
                .is_some_and(|scope| scope.state() == ExecutionScopeState::Created)
            {
                ctx.built
                    .platform
                    .start_scope(root_scope)
                    .map_err(|error| format!("start scope {root_scope}: {error}"))?;
            }
            match ctx.scheduler.scope_state(root_scope) {
                Some(rhetsim_runtime::scheduler::ScopeRunState::Created) => ctx
                    .scheduler
                    .start_scope(root_scope)
                    .map_err(|error| format!("start scope {root_scope}: {error}"))?,
                Some(rhetsim_runtime::scheduler::ScopeRunState::Stopped) => ctx
                    .scheduler
                    .restart_scope(root_scope)
                    .map_err(|error| format!("start scope {root_scope}: {error}"))?,
                Some(rhetsim_runtime::scheduler::ScopeRunState::Paused) => ctx
                    .scheduler
                    .resume_scope(root_scope)
                    .map_err(|error| format!("resume scope {root_scope}: {error}"))?,
                _ => {}
            }
        }
        let (record_start, timeline, base_ns) = {
            let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                shared.reboots == 0,
                shared.timeline.clone(),
                shared.timeline_base_ns,
            )
        };
        if record_start {
            record_timeline_handle(
                &timeline,
                base_ns,
                "boot.start",
                format!(
                    "manifest={} max_steps={} harts={}",
                    self.prep.expanded.name, self.prep.max_steps, 0
                ),
            );
        }
        self.refresh_hook_deadline();
        Ok(())
    }

    fn after_quantum(&mut self, ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        if let Some(error) = self.take_device_error() {
            return Err(error);
        }
        let mtime = self.clint.mtime();
        // Scheduled hotplug actions and mediated guest slot requests.
        if !self.prep.slot_actions.is_empty() {
            while let Some(action) = self.prep.slot_actions.get(self.slots_next_action) {
                if action.at_ticks > mtime {
                    break;
                }
                let action = action.clone();
                self.slots_next_action += 1;
                let Some(controller) = ctx.built.hotplug.as_mut() else {
                    warn!(
                        target: "boot",
                        "slot action for '{}' ignored: no hotplug controller",
                        action.slot
                    );
                    continue;
                };
                let submit = controller.submit(rhetsim_hotplug::SlotRequest {
                    request_id: action.request_id,
                    slot: action.slot.clone(),
                    action: action.action.clone(),
                });
                if submit.accepted {
                    info!(
                        target: "boot",
                        "action submitted slot={} action={} request_id={}",
                        submit.slot,
                        submit.action,
                        submit.request_id
                    );
                } else {
                    warn!(
                        target: "boot",
                        "action denied slot={} action={} reason={}",
                        submit.slot,
                        submit.action,
                        submit.reason.as_deref().unwrap_or("-")
                    );
                }
            }
        }
        if ctx.built.hotplug.is_some() {
            let completions = ctx.built.hotplug_step();
            for completion in &completions {
                crate::boot::hotplug::log_completion(completion);
            }
        }
        // Advance modeled timing devices.
        if let Err(error) = self
            .timing
            .advance_ticks(mtime, 1_000_000_000 / TIMEBASE_HZ)
        {
            self.root_stop.store(true, Ordering::Release);
            return Err(format!("timing advance failed: {error}"));
        }
        // Guest power-control requests.
        {
            let mut ops = BootDomainOps {
                expanded: Arc::clone(&self.prep.expanded),
                manifest_dir: self.prep.manifest_dir.clone(),
            };
            power::service_power_requests(
                ctx.built,
                ctx.scheduler,
                &mut ops,
                &self.prep.active_children,
            );
        }
        self.log_halted_children(ctx.scheduler);
        // Scripted serial input.
        if let Some(bytes) = self.prep.console.uart_input.as_deref() {
            if !self.uart_input_sent && mtime >= self.prep.console.uart_input_at {
                self.root_uart.push_input(bytes);
                self.uart_input_sent = true;
            }
        }
        if let Some(bytes) = self.prep.console.aux_uart_input.as_deref() {
            if !self.aux_input_sent && mtime >= self.prep.console.aux_input_at {
                if let Some(aux) = self.aux_uart.as_ref() {
                    aux.push_input(bytes);
                }
                self.aux_input_sent = true;
            }
        }
        for (index, (at, bytes)) in self.prep.console.timed_uart_inputs.iter().enumerate() {
            if !self.timed_uart_sent[index] && mtime >= *at {
                self.root_uart.push_input(bytes);
                self.timed_uart_sent[index] = true;
            }
        }
        if let Some(aux) = self.aux_uart.as_ref() {
            for (index, (at, bytes)) in self.prep.console.timed_aux_inputs.iter().enumerate() {
                if !self.timed_aux_sent[index] && mtime >= *at {
                    aux.push_input(bytes);
                    self.timed_aux_sent[index] = true;
                }
            }
        }
        for (index, (child, at, bytes)) in self.prep.console.child_uart_inputs.iter().enumerate() {
            if self.child_input_sent[index] {
                continue;
            }
            let child_now = self
                .child_clints
                .get(*child)
                .map(|clint| clint.mtime())
                .unwrap_or(mtime);
            if child_now < *at {
                continue;
            }
            let running = self
                .prep
                .active_children
                .get(*child)
                .and_then(|path| ctx.built.platform.power_state(path))
                .is_some_and(|state| {
                    matches!(
                        state,
                        rhetsim_component::DomainPowerState::On
                            | rhetsim_component::DomainPowerState::Suspended
                    )
                });
            if !running {
                continue;
            }
            if let Some(uart) = self.child_uarts.get(*child) {
                uart.push_input(bytes);
                self.child_input_sent[index] = true;
            }
        }
        // Timed memory dump.
        if !self.dump_done {
            if let Some(at) = self.prep.console.dump_at_ticks {
                if mtime >= at {
                    if let Some(dram) = self.dump_dram.as_ref() {
                        dump_guest_memory(dram.as_ref(), self.dump_base, &self.prep.mem_dumps);
                        dump_guest_memory_bin(
                            dram.as_ref(),
                            self.dump_base,
                            &self.prep.mem_bin_dumps,
                        );
                    }
                    self.dump_done = true;
                }
            }
        }
        // Platform profile hooks: before CPU batch (frame/job limits).
        let steps = ctx
            .scheduler
            .free_running_scope(self.root_scope)
            .and_then(|spec| spec.last_stats.as_ref().map(|stats| stats.steps))
            .unwrap_or(0);
        let frames = sum_unit_metric(&self.metrics_units, "frames");
        let kpu_jobs = profile_jobs(&self.profile_devices, "kpu");
        let output_snapshot = self
            .buffers
            .lock()
            .map(|buffers| buffers.root.clone())
            .unwrap_or_default();
        {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(stop) = shared.hooks.before_exec(&mut profiles::BeforeExec {
                steps,
                frames,
                kpu_jobs,
                output: &output_snapshot,
                stop: self.root_stop.as_ref(),
            }) {
                info!(target: "boot", "{}", stop.message);
                self.root_stop.store(true, Ordering::Relaxed);
            }
        }
        // Auxiliary UART output.
        let mut aux_chunk = Vec::new();
        if let Some(aux) = self.aux_uart.as_ref() {
            aux_chunk = aux.take_output();
            if !aux_chunk.is_empty() {
                if let Ok(mut sink) = self.prep.console.aux_sink.lock() {
                    if let Some(writer) = sink.as_mut() {
                        writer
                            .write_all(&aux_chunk)
                            .map_err(|error| format!("Failed to write aux UART output: {error}"))?;
                        let _ = writer.flush();
                    }
                }
            }
        }
        let output_snapshot = self
            .buffers
            .lock()
            .map(|buffers| buffers.root.clone())
            .unwrap_or_default();
        let devices_idle = self.timing.next_event_ns().is_none();
        {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(stop) = shared.hooks.after_uart(&mut profiles::AfterUart {
                steps,
                output: &output_snapshot,
                aux_output: &aux_chunk,
                devices_idle,
                stop: self.root_stop.as_ref(),
            }) {
                info!(target: "boot", "{}", stop.message);
                self.root_stop.store(true, Ordering::Relaxed);
            }
        }
        self.scan_child_stop_markers();
        self.refresh_hook_deadline();
        Ok(())
    }

    fn finish(&mut self, ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        if let Some(error) = self.take_device_error() {
            return Err(error);
        }
        let mtime_ns = clint_ticks_to_ns(self.clint.mtime());
        let request = self
            .finisher
            .as_ref()
            .and_then(|finisher| finisher.take_request());
        let stats = ctx
            .scheduler
            .free_running_scope(self.root_scope)
            .and_then(|spec| spec.last_stats.as_ref())
            .map(|stats| (stats.steps, stats.idle_ticks))
            .unwrap_or((0, 0));
        let (pc, halted) = ctx
            .scheduler
            .free_running_scope(self.root_scope)
            .map(|spec| {
                let pc = spec.harts.first().map(|hart| hart.pc()).unwrap_or(0);
                let halted =
                    !spec.harts.is_empty() && spec.harts.iter().all(|hart| hart.is_halted());
                (pc, halted)
            })
            .unwrap_or((0, false));
        let media = if self
            .metrics_units
            .iter()
            .any(|unit| unit_has_metric(unit, "frames"))
        {
            Some(profiles::MediaStats {
                frames: sum_unit_metric(&self.metrics_units, "frames"),
                kpu_jobs: profile_jobs(&self.profile_devices, "kpu"),
                first_checksum: first_unit_metric(&self.metrics_units, "first_checksum") as u32,
            })
        } else {
            None
        };
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.hooks.finish(&profiles::Finish {
            devices: &self.profile_devices,
            media,
        });
        shared.steps_total = shared.steps_total.saturating_add(stats.0);
        shared.idle_ticks_total = shared.idle_ticks_total.saturating_add(stats.1);
        let exit_time = shared.timeline_base_ns.saturating_add(mtime_ns);
        shared.exit_time_ns = exit_time;
        shared.last_pc = pc;
        shared.last_halted = halted;
        let timeline = shared.timeline.clone();
        match request {
            Some(ResetRequest::PowerOff) => {
                info!(target: "boot", "guest poweroff requested");
                shared.poweroff = true;
                record_timeline_handle(
                    &timeline,
                    exit_time,
                    "boot.poweroff",
                    format!("steps={}", stats.0),
                );
            }
            Some(ResetRequest::Failure) => {
                error!(target: "boot", "guest reported failure via the SiFive test finisher");
                shared.guest_failure = true;
                record_timeline_handle(
                    &timeline,
                    exit_time,
                    "boot.failure",
                    format!("steps={}", stats.0),
                );
            }
            Some(ResetRequest::Reset) => {
                if shared.reboots >= self.prep.max_reboots {
                    warn!(
                        target: "boot",
                        "guest reset requested but --max-reboots ({}) is exhausted",
                        self.prep.max_reboots
                    );
                    shared.reset_exhausted = true;
                    record_timeline_handle(
                        &timeline,
                        exit_time,
                        "boot.reset_exhausted",
                        format!(
                            "reboots={} max_reboots={}",
                            shared.reboots, self.prep.max_reboots
                        ),
                    );
                } else {
                    shared.reboots += 1;
                    info!(
                        target: "boot",
                        "guest reset: rebooting ({}/{})",
                        shared.reboots,
                        self.prep.max_reboots
                    );
                    record_timeline_handle(
                        &timeline,
                        exit_time,
                        "boot.reboot",
                        format!("reboot={}/{}", shared.reboots, self.prep.max_reboots),
                    );
                    shared.timeline_base_ns = exit_time;
                }
            }
            None => {}
        }
        shared.last_request = request;
        Ok(())
    }

    fn reset_requested(&mut self, _built: &BuiltPlatform) -> bool {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.last_request == Some(ResetRequest::Reset) && !shared.reset_exhausted
    }
}
