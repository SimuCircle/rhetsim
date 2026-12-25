use super::*;

impl Session {
    /// Pending guest exit request, latching it once for lifecycle handling.
    pub fn take_exit_request(&mut self) -> Option<ExitRequest> {
        let request = self
            .runtime
            .as_mut()
            .and_then(|runtime| runtime.take_exit_request())?;
        if !self.exit_seen {
            self.exit_seen = true;
            let (kind, code) = match request.kind {
                ExitKind::PowerOff => ("poweroff", 0),
                ExitKind::Failure => ("failure", request.code.unwrap_or(0)),
                ExitKind::Reset => ("reset", request.code.unwrap_or(0)),
            };
            if request.kind == ExitKind::Failure && self.exit_code == 0 {
                self.exit_code = 1;
            }
            let detail = format!("kind={kind} code={code}");
            self.record_with_active("session.guest_exit", detail.clone());
            self.push_event("session.guest_exit", Audience::User, None, Some(detail));
        }
        Some(request)
    }

    /// Advance one step and apply all queued commands in order.
    pub fn advance_step(&mut self) -> Vec<CommandOutcome> {
        self.step += 1;
        self.set_timeline_step();
        let outcomes = self.drain_commands();
        self.drain_hotplug_completions();
        outcomes
    }

    /// One Session tick: apply queued commands at the step boundary, then run
    /// one runtime budget if the session is still running.
    pub fn tick(&mut self, budget_ns: u64) -> OrchestrationResult<Vec<CommandOutcome>> {
        if budget_ns > 0 {
            self.last_budget_ns = budget_ns;
        }
        self.step += 1;
        self.set_timeline_step();
        let outcomes = self.drain_commands();
        if self.state == SessionState::Running {
            if let Some(runtime) = &mut self.runtime {
                runtime.step(budget_ns)?;
                self.last_sim_ns = Some(runtime.now_ns());
            }
            self.drain_hotplug_completions();
        }
        Ok(outcomes)
    }

    fn record_session_error(&mut self, operation: &str, error: &str) {
        let detail = format!("operation={operation} error={error}");
        self.record_with_active("session.error", detail.clone());
        self.push_event("session.error", Audience::User, None, Some(detail));
    }

    /// Stop a running session (idempotent).
    pub fn stop(&mut self) -> OrchestrationResult<()> {
        if self.state == SessionState::Running {
            if let Some(runtime) = &mut self.runtime {
                if let Err(error) = runtime.stop() {
                    self.record_session_error("stop", &error.to_string());
                    return Err(error);
                }
            }
            self.state = SessionState::Stopped;
            self.record_with_active("session.state", "state=stopped".to_string());
            self.push_event(
                "session.stopped",
                Audience::User,
                None,
                Some("state=stopped".to_string()),
            );
        }
        Ok(())
    }

    /// Resume a created/stopped session.
    pub fn run(&mut self) -> OrchestrationResult<()> {
        if matches!(self.state, SessionState::Created | SessionState::Stopped) {
            let kind = if self.state == SessionState::Created {
                "session.started"
            } else {
                "session.resumed"
            };
            if let Some(runtime) = &mut self.runtime {
                if let Err(error) = runtime.start() {
                    self.record_session_error("start", &error.to_string());
                    return Err(error);
                }
            }
            self.state = SessionState::Running;
            self.record_with_active("session.state", "state=running".to_string());
            self.push_event(
                kind,
                Audience::User,
                None,
                Some("state=running".to_string()),
            );
        }
        Ok(())
    }

    fn enter_shutting_down(&mut self) {
        if self.state != SessionState::ShuttingDown {
            self.state = SessionState::ShuttingDown;
            self.record_with_active("session.state", "state=shutting_down".to_string());
            self.push_event(
                "session.state",
                Audience::User,
                None,
                Some("state=shutting_down".to_string()),
            );
        }
    }

    /// Shut the session down gracefully, capturing final metrics/checker
    /// snapshots. Idempotent once destroyed.
    pub fn shutdown(&mut self) -> OrchestrationResult<()> {
        self.shutdown_impl(true)
    }

    /// Shut the session down without waiting for guest poweroff.
    pub fn shutdown_force(&mut self) -> OrchestrationResult<()> {
        self.shutdown_impl(false)
    }

    fn record_shutdown_event(&mut self, detail: impl Into<String>) {
        let detail = detail.into();
        self.record_with_active("session.shutdown", detail.clone());
        self.push_event("session.shutdown", Audience::User, None, Some(detail));
    }

    fn shutdown_impl(&mut self, graceful: bool) -> OrchestrationResult<()> {
        if self.state == SessionState::Destroyed {
            return Ok(());
        }
        let was_running = self.state == SessionState::Running;
        self.last_sim_ns = self.now_ns().or(self.last_sim_ns);
        let mut errors = Vec::new();
        let pending_exit = self.take_exit_request();
        if was_running && pending_exit.is_none() && graceful {
            self.enter_shutting_down();
            let request = self
                .runtime
                .as_mut()
                .map(|runtime| runtime.request_guest_poweroff());
            match request {
                Some(Ok(true)) => {
                    self.record_shutdown_event(format!(
                        "request=poweroff timeout_steps={SHUTDOWN_TIMEOUT_STEPS}"
                    ));
                    let mut exited = false;
                    for _ in 0..SHUTDOWN_TIMEOUT_STEPS {
                        if self.take_exit_request().is_some() {
                            exited = true;
                            break;
                        }
                        let budget = self.last_budget_ns.max(1);
                        let step = self.runtime.as_mut().map(|runtime| runtime.step(budget));
                        match step {
                            Some(Ok(_)) => {
                                self.last_sim_ns = self.now_ns().or(self.last_sim_ns);
                                self.drain_hotplug_completions();
                            }
                            Some(Err(error)) => {
                                errors.push(error.to_string());
                                break;
                            }
                            None => break,
                        }
                        if self.take_exit_request().is_some() {
                            exited = true;
                            break;
                        }
                    }
                    if !exited {
                        self.record_shutdown_event("mode=force reason=timeout");
                    }
                }
                Some(Ok(false)) => {
                    self.record_shutdown_event("request=poweroff result=unsupported mode=force");
                }
                Some(Err(error)) => {
                    errors.push(error.to_string());
                    self.record_shutdown_event("mode=force reason=poweroff-request-error");
                }
                None => {}
            }
        }
        self.enter_shutting_down();
        if let Some(runtime) = self.runtime.as_mut() {
            if let Err(error) = runtime.finish() {
                errors.push(format!("finish: {error}"));
            }
            if let Err(error) = runtime.stop() {
                errors.push(format!("stop: {error}"));
            }
        }
        self.capture_runtime_state();
        if self.checker_failed() && self.exit_code == 0 {
            self.exit_code = 1;
        }
        self.runtime = None;
        self.state = SessionState::Destroyed;
        let exit_code = self.exit_code;
        self.record_with_active(
            "session.state",
            format!("state=destroyed exit_code={exit_code}"),
        );
        self.push_event(
            "session.destroyed",
            Audience::User,
            None,
            Some(format!("state=destroyed exit_code={exit_code}")),
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(OrchestrationError::runtime(errors.join("; ")))
        }
    }
}
