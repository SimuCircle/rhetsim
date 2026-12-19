//! Boot preparation: asset plan, profiles, harts, slots and console setup.

use super::*;

pub(super) fn boot_services_required(document: &ManifestDocument, parsed: &ParsedArgs) -> bool {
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
    pub(super) fn prepare(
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

        let component_catalog = catalog().map_err(crate::cli::CliError::runtime)?;
        let scope_plan = rhetsim_realizer::plan_scopes(view.expanded(), &component_catalog)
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

        let has_role = |unit: &rhetsim_manifest::ExpandedUnit, role: rhetsim_kit::ComponentRole| {
            rhetsim_kit::behavior::class_has_role(Some(&component_catalog), &unit.kind, role)
        };
        let executable_count = |domain: &DomainView<'_>| {
            domain
                .units()
                .iter()
                .filter(|unit| has_role(unit, rhetsim_kit::ComponentRole::Executable))
                .count()
        };
        let root_harts = executable_count(&view);
        let shared_harts: usize = shared_boot_domains
            .iter()
            .filter_map(|path| DomainView::at(&expanded, path).ok())
            .map(|domain| executable_count(&domain))
            .sum();
        let num_harts = root_harts + shared_harts;
        if num_harts == 0 {
            return Err(crate::cli::CliError::runtime(
                "boot requires at least one executable unit",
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
                         regenerate the DTB with `rhetsim -machine ... -smp {num_harts} --dtb-out <file>` \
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
            && view.units().iter().any(|unit| {
                (has_role(unit, rhetsim_kit::ComponentRole::TimerSource)
                    || has_role(unit, rhetsim_kit::ComponentRole::IrqProvider))
                    && crate::cfg_bool(&unit.config, "local_core_view", false)
            });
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
            catalog: Arc::new(component_catalog),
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
