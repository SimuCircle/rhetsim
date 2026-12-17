//! Boot platform hooks and domain power lifecycle.

use super::*;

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
        let mut harts = std::mem::take(&mut spec.harts);
        for hart in &mut harts {
            hart.reset_state()
                .map_err(|error| format!("child CPU reset: {error}"))?;
            if let Some(ctx) = &context {
                hart.reload_boot(ctx)
                    .map_err(|error| format!("child boot preparation: {error}"))?;
            }
        }
        if let Some((linux, explicit_dtb)) = boot_kind {
            let entry = harts.first().map(|hart| hart.pc()).unwrap_or(0);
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
        spec.harts = harts;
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
    fn all_free_running_scopes(&self) -> Vec<ScopeId> {
        std::iter::once(self.root_scope)
            .chain(self.child_scopes.iter().copied())
            .collect()
    }

    fn total_insn_count(&self, scheduler: &Scheduler) -> u64 {
        self.all_free_running_scopes()
            .into_iter()
            .filter_map(|scope| scheduler.free_running_scope(scope))
            .flat_map(|spec| spec.harts.iter().map(|hart| hart.insn_count()))
            .fold(0u64, u64::saturating_add)
    }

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
            .unwrap_or(rhetsim_kit::DomainPowerState::On);
        let root_allowed = !has_sequence || matches!(root_power, rhetsim_kit::DomainPowerState::On);
        if root_allowed {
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
        if !self.prep.shared_boot_domains.is_empty() {
            if self.prep.max_steps != u64::MAX {
                let total_steps = self.total_insn_count(ctx.scheduler);
                if total_steps >= self.prep.max_steps {
                    self.root_stop.store(true, Ordering::Release);
                }
            }
            // Shared-device scopes share one timer; advance idle time only
            // when every live hart in the group is parked, and never from a
            // single parked scope while another scope still executes.
            let mut any_running = false;
            let mut deadline = u64::MAX;
            for scope in self.all_free_running_scopes() {
                let Some(spec) = ctx.scheduler.free_running_scope(scope) else {
                    continue;
                };
                for hart in &spec.harts {
                    if hart.is_halted() {
                        continue;
                    }
                    if hart.is_waiting_for_interrupt() {
                        deadline = deadline.min(hart.wake_deadline(IDLE_HORIZON_TICKS));
                    } else {
                        any_running = true;
                    }
                }
            }
            if !any_running {
                deadline = deadline.min(self.hook_deadline.load(Ordering::Acquire));
                if let Some(ns) = self.timing.next_event_ns() {
                    let tick = ns.div_ceil(1_000_000_000 / TIMEBASE_HZ);
                    deadline = deadline.min(tick);
                }
                if deadline == u64::MAX {
                    if !self.prep.root_engine_interactive {
                        warn!(
                            target: "boot",
                            "all shared-device harts parked with no reachable timer; stopping"
                        );
                        self.root_stop.store(true, Ordering::Release);
                    }
                } else {
                    let now = self.clint.mtime();
                    if deadline > now {
                        let advance = (deadline - now).min(IDLE_BATCH_JUMP);
                        self.clint.tick(advance);
                    }
                }
            }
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
                        rhetsim_kit::DomainPowerState::On
                            | rhetsim_kit::DomainPowerState::Suspended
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
        let steps = if self.prep.shared_boot_domains.is_empty() {
            ctx.scheduler
                .free_running_scope(self.root_scope)
                .and_then(|spec| spec.last_stats.as_ref().map(|stats| stats.steps))
                .unwrap_or(0)
        } else {
            self.total_insn_count(ctx.scheduler)
        };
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
        let mut idle_ticks = 0u64;
        for scope in self.all_free_running_scopes() {
            if let Some(spec) = ctx.scheduler.free_running_scope(scope) {
                if let Some(stats) = &spec.last_stats {
                    idle_ticks = idle_ticks.saturating_add(stats.idle_ticks);
                }
            }
        }
        let stats = if self.prep.shared_boot_domains.is_empty() {
            ctx.scheduler
                .free_running_scope(self.root_scope)
                .and_then(|spec| spec.last_stats.as_ref())
                .map(|stats| (stats.steps, stats.idle_ticks))
                .unwrap_or((0, 0))
        } else {
            (self.total_insn_count(ctx.scheduler), idle_ticks)
        };
        let primary_scope = if ctx.scheduler.free_running_scope(self.root_scope).is_some() {
            self.root_scope
        } else {
            self.child_scopes
                .first()
                .copied()
                .unwrap_or(self.root_scope)
        };
        let (pc, halted) = ctx
            .scheduler
            .free_running_scope(primary_scope)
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
