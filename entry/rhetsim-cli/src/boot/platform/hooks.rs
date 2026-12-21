//! Boot platform hooks and domain power lifecycle.

use super::*;
use rhetsim_core::sync::MutexExt;

fn unit_has_metric(unit: &Arc<Mutex<Box<dyn Unit>>>, name: &str) -> bool {
    let guard = unit.lock_or_recover();
    guard
        .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
        .is_some_and(|source| source.metric_descs().iter().any(|desc| desc.name == name))
}

fn unit_metric(unit: &Arc<Mutex<Box<dyn Unit>>>, name: &str) -> u64 {
    let guard = unit.lock_or_recover();
    guard
        .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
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

struct FinishSnapshot {
    request: Option<ExitRequest>,
    now_ns: u64,
    stats: (u64, u64),
    pc: u64,
    halted: bool,
    media: Option<profiles::MediaStats>,
}

struct BootDomainOps;

impl BootDomainOps {
    fn reset_domain(
        &self,
        domain: &DomainPath,
        built: &mut BuiltPlatform,
        scheduler: &mut Scheduler,
        _reload_assets: bool,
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
            // The shared control lifecycle (attached at boot) discards state
            // on power-off and reloads the boot context on cold boot.
            return Ok(());
        }
        Err(format!(
            "active child '{}' scope {} has no power lifecycle",
            domain.as_str(),
            scope
        ))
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
    /// Consume one pending request from the platform's shutdown sinks.
    fn poll_exit_sinks(&self) -> Option<ExitRequest> {
        for sink in &self.exit_sinks {
            if let Some(request) = sink.take_exit_request() {
                return Some(request);
            }
        }
        None
    }

    /// Poll shutdown sinks and latch the first request of this boot.
    fn capture_exit_request(&self) -> bool {
        if self.shared.lock_or_recover().pending_exit.is_some() {
            return false;
        }
        let Some(request) = self.poll_exit_sinks() else {
            return false;
        };
        let mut shared = self.shared.lock_or_recover();
        if shared.pending_exit.is_none() {
            shared.pending_exit = Some(request);
            shared.exit_delivered = false;
        }
        true
    }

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
        self.device_error.lock_or_recover().take()
    }

    fn scan_child_stop_markers(&mut self) {
        if self.prep.console.child_stop_markers.is_empty() {
            return;
        }
        let buffers = self.buffers.lock_or_recover();
        let mut shared = self.shared.lock_or_recover();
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

    fn run_boot_sequence(&self, ctx: &mut RuntimeContext<'_>) -> Result<bool, String> {
        let has_sequence = !self.prep.sequence.is_empty();
        initialize_scope_power(ctx.built, ctx.scheduler, has_sequence)?;
        if has_sequence {
            let mut ops = BootDomainOps;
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
        Ok(has_sequence)
    }

    fn start_root_scope(
        &self,
        ctx: &mut RuntimeContext<'_>,
        has_sequence: bool,
    ) -> Result<(), String> {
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
        Ok(())
    }

    fn record_boot_start(&self) {
        let (record_start, timeline) = {
            let shared = self.shared.lock_or_recover();
            (shared.reboots == 0, shared.timeline.clone())
        };
        if record_start {
            record_timeline_handle(
                &timeline,
                0,
                "boot.start",
                format!(
                    "manifest={} max_steps={} harts={}",
                    self.prep.expanded.name, self.prep.max_steps, 0
                ),
            );
        }
    }

    fn service_shared_group(&mut self, scheduler: &Scheduler) {
        if !self.prep.shared_boot_domains.is_empty() {
            if self.prep.max_steps != u64::MAX {
                let total_steps = self.total_insn_count(scheduler);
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
                let Some(spec) = scheduler.free_running_scope(scope) else {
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
                    let now = self.timer.time_ticks();
                    if deadline > now {
                        let advance = (deadline - now).min(IDLE_BATCH_JUMP);
                        self.timer.tick(advance);
                    }
                }
            }
        }
    }

    fn service_hotplug(&mut self, built: &mut BuiltPlatform, mtime: u64) {
        // Submit scheduled hotplug actions. The driver advances the controller
        // exactly once per step via BuiltPlatform::hotplug_step.
        if !self.prep.slot_actions.is_empty() {
            while let Some(action) = self.prep.slot_actions.get(self.slots_next_action) {
                if action.at_ticks > mtime {
                    break;
                }
                let action = action.clone();
                self.slots_next_action += 1;
                let Some(controller) = built.hotplug.as_mut() else {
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
    }

    fn advance_timing(&self, now_ns: u64) -> Result<(), String> {
        // Advance modeled timing devices on the authoritative SimClock axis.
        if let Err(error) = self.timing.advance_to(now_ns) {
            self.root_stop.store(true, Ordering::Release);
            return Err(format!("timing advance failed: {error}"));
        }
        Ok(())
    }

    fn service_power(&mut self, built: &mut BuiltPlatform, scheduler: &mut Scheduler) {
        // Guest power-control requests.
        {
            let mut ops = BootDomainOps;
            power::service_power_requests(built, scheduler, &mut ops, &self.prep.active_children);
        }
    }

    fn service_scripted_input(&mut self, built: &BuiltPlatform, mtime: u64) {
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
                .child_timers
                .get(*child)
                .map(|timer| timer.time_ticks())
                .unwrap_or(mtime);
            if child_now < *at {
                continue;
            }
            let running = self
                .prep
                .active_children
                .get(*child)
                .and_then(|path| built.platform.power_state(path))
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
    }

    fn service_timed_dump(&mut self, mtime: u64) {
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
    }

    fn service_profile_hooks(&mut self, scheduler: &Scheduler) -> Result<(), String> {
        // Platform profile hooks: before CPU batch (frame/job limits).
        let steps = if self.prep.shared_boot_domains.is_empty() {
            scheduler
                .free_running_scope(self.root_scope)
                .and_then(|spec| spec.last_stats.as_ref().map(|stats| stats.steps))
                .unwrap_or(0)
        } else {
            self.total_insn_count(scheduler)
        };
        let frames = sum_unit_metric(&self.metrics_units, "frames");
        let kpu_jobs = profile_jobs(&self.profile_devices, "kpu");
        let output_snapshot = self.buffers.lock_or_recover().root.clone();
        {
            let mut shared = self.shared.lock_or_recover();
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
                {
                    let mut sink = self.prep.console.aux_sink.lock_or_recover();
                    if let Some(writer) = sink.as_mut() {
                        writer
                            .write_all(&aux_chunk)
                            .map_err(|error| format!("Failed to write aux UART output: {error}"))?;
                        let _ = writer.flush();
                    }
                }
            }
        }
        let output_snapshot = self.buffers.lock_or_recover().root.clone();
        let devices_idle = self.timing.next_event_ns().is_none();
        {
            let mut shared = self.shared.lock_or_recover();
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
        Ok(())
    }

    fn finish_snapshot(&mut self, scheduler: &Scheduler) -> FinishSnapshot {
        let now_ns = scheduler.now_ns();
        let pending = self.shared.lock_or_recover().pending_exit.take();
        let request = pending.or_else(|| self.poll_exit_sinks());
        let mut idle_ticks = 0u64;
        for scope in self.all_free_running_scopes() {
            if let Some(spec) = scheduler.free_running_scope(scope) {
                if let Some(stats) = &spec.last_stats {
                    idle_ticks = idle_ticks.saturating_add(stats.idle_ticks);
                }
            }
        }
        let stats = if self.prep.shared_boot_domains.is_empty() {
            scheduler
                .free_running_scope(self.root_scope)
                .and_then(|spec| spec.last_stats.as_ref())
                .map(|stats| (stats.steps, stats.idle_ticks))
                .unwrap_or((0, 0))
        } else {
            (self.total_insn_count(scheduler), idle_ticks)
        };
        let primary_scope = if scheduler.free_running_scope(self.root_scope).is_some() {
            self.root_scope
        } else {
            self.child_scopes
                .first()
                .copied()
                .unwrap_or(self.root_scope)
        };
        let (pc, halted) = scheduler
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
        FinishSnapshot {
            request,
            now_ns,
            stats,
            pc,
            halted,
            media,
        }
    }

    fn apply_finish(&self, snapshot: FinishSnapshot) {
        let FinishSnapshot {
            request,
            now_ns,
            stats,
            pc,
            halted,
            media,
        } = snapshot;
        let mut shared = self.shared.lock_or_recover();
        shared.hooks.finish(&profiles::Finish {
            devices: &self.profile_devices,
            media,
        });
        shared.steps_total = shared.steps_total.saturating_add(stats.0);
        shared.idle_ticks_total = shared.idle_ticks_total.saturating_add(stats.1);
        let exit_time = now_ns;
        shared.exit_time_ns = exit_time;
        shared.last_pc = pc;
        shared.last_halted = halted;
        let timeline = shared.timeline.clone();
        match request {
            Some(ExitRequest {
                kind: ExitKind::PowerOff,
                ..
            }) => {
                info!(target: "boot", "guest poweroff requested");
                shared.poweroff = true;
                record_timeline_handle(
                    &timeline,
                    exit_time,
                    "boot.poweroff",
                    format!("steps={}", stats.0),
                );
            }
            Some(ExitRequest {
                kind: ExitKind::Failure,
                code,
            }) => {
                match code {
                    Some(code) => {
                        error!(target: "boot", "guest reported failure via a shutdown endpoint (code {code})")
                    }
                    None => {
                        error!(target: "boot", "guest reported failure via a shutdown endpoint")
                    }
                }
                shared.guest_failure = true;
                record_timeline_handle(
                    &timeline,
                    exit_time,
                    "boot.failure",
                    format!("steps={}", stats.0),
                );
            }
            Some(ExitRequest {
                kind: ExitKind::Reset,
                ..
            }) => {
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
                }
            }
            None => {}
        }
        shared.last_request = request;
    }
}

impl PlatformHooks for BootPlatformHooks {
    fn start(&mut self, ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        let has_sequence = self.run_boot_sequence(ctx)?;
        self.start_root_scope(ctx, has_sequence)?;
        self.record_boot_start();
        if self.capture_exit_request() {
            self.root_stop.store(true, Ordering::Release);
        }
        self.refresh_hook_deadline();
        Ok(())
    }

    fn after_quantum(&mut self, ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        if let Some(error) = self.take_device_error() {
            return Err(error);
        }
        if self.capture_exit_request() {
            self.root_stop.store(true, Ordering::Release);
        }
        self.service_shared_group(ctx.scheduler);
        let mtime = self.timer.time_ticks();
        let now_ns = ctx.scheduler.now_ns();
        self.service_hotplug(ctx.built, mtime);
        self.advance_timing(now_ns)?;
        self.service_power(ctx.built, ctx.scheduler);
        self.log_halted_children(ctx.scheduler);
        self.service_scripted_input(ctx.built, mtime);
        self.service_timed_dump(mtime);
        self.service_profile_hooks(ctx.scheduler)?;
        self.scan_child_stop_markers();
        self.refresh_hook_deadline();
        Ok(())
    }

    fn finish(&mut self, ctx: &mut RuntimeContext<'_>) -> Result<(), String> {
        if let Some(error) = self.take_device_error() {
            return Err(error);
        }
        let snapshot = self.finish_snapshot(ctx.scheduler);
        self.apply_finish(snapshot);
        Ok(())
    }

    fn reset_requested(&mut self, _built: &BuiltPlatform) -> bool {
        let mut shared = self.shared.lock_or_recover();
        let is_reset = shared
            .pending_exit
            .as_ref()
            .or(shared.last_request.as_ref())
            .is_some_and(|request| request.kind == ExitKind::Reset);
        if is_reset && !shared.reset_exhausted && !shared.exit_delivered {
            shared.exit_delivered = true;
            true
        } else {
            false
        }
    }

    fn take_exit_request(&mut self) -> Option<ExitRequest> {
        let mut shared = self.shared.lock_or_recover();
        if shared.exit_delivered {
            return None;
        }
        let request = shared.pending_exit.or(shared.last_request);
        if request.is_some() {
            shared.exit_delivered = true;
        }
        request
    }

    fn request_guest_poweroff(&mut self, _ctx: &mut RuntimeContext<'_>) -> Result<bool, String> {
        // Deterministic boot platforms do not expose an ACPI power button;
        // accept the host poweroff request as a latched platform exit so the
        // session runs the normal finish/dump/evidence shutdown path instead
        // of timing out into a forced stop.
        let mut shared = self.shared.lock_or_recover();
        if shared.pending_exit.is_none() && shared.last_request.is_none() {
            shared.pending_exit = Some(ExitRequest {
                kind: ExitKind::PowerOff,
                code: None,
            });
            shared.exit_delivered = false;
            info!(target: "boot", "host poweroff requested");
            self.root_stop.store(true, Ordering::Release);
        }
        Ok(true)
    }
}
