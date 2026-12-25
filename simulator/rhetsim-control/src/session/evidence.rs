//! Evidence and timeline persistence for sessions.

use super::*;
use rhetsim_core::sync::MutexExt;

impl Session {
    /// Record canonical startup events for preloaded IP packages.
    pub fn record_preloaded_ips(&mut self, records: &[rhetsim_ip::IpEvidence]) {
        for record in records {
            let detail = format!("{} origin=startup", record.event_detail());
            self.record_event_correlated("ip.loaded", "ip", detail.clone());
            self.emit_event("ip.loaded", Audience::Dev, Some(detail));
        }
    }

    /// Record the deterministic run-start and topology timeline events.
    pub fn record_start_and_topology(
        &mut self,
        document: &rhetsim_manifest::ManifestDocument,
        metadata: &EvidenceMetadata,
        built: &crate::execute::BuiltPlatform,
    ) {
        self.record_event_correlated(
            "session.start",
            "run",
            format!(
                "manifest={} source={} backend={} seed={} checker_mode={} replayable={}",
                document.name(),
                metadata.source.as_deref().unwrap_or("-"),
                metadata.backend.as_deref().unwrap_or("-"),
                metadata.seed,
                metadata.checker_mode.as_deref().unwrap_or("-"),
                metadata.replayable
            ),
        );
        self.record_event_correlated(
            "topology.platform",
            "topology",
            format!(
                "name={} domains={} units={} executable_units={} scopes={} boundaries={}",
                built.platform.name,
                built.platform.domains.len(),
                built.platform.all_units().len(),
                built.exec_units.len(),
                built.scopes.len(),
                built.platform.boundaries().len()
            ),
        );
        for domain in &built.platform.domains {
            self.record_event_correlated(
                "topology.domain",
                "topology",
                format!(
                    "path={} units={}",
                    domain.path.as_str(),
                    domain.units.inner().all_units().len()
                ),
            );
        }
        for scope in &built.scopes {
            self.record_event_correlated(
                "topology.scope",
                "topology",
                format!(
                    "id={} mode={} units={} exec_units={}",
                    scope.id,
                    scope.mode.name(),
                    scope.units.len(),
                    scope.exec_units
                ),
            );
        }
        if let Some(hotplug) = &built.hotplug {
            for slot in hotplug.snapshot().slots {
                self.record_event_correlated(
                    "topology.slot",
                    "topology",
                    format!(
                        "id={} template={} presence={} power={} attention={} state={}",
                        slot.id,
                        slot.template,
                        slot.presence.name(),
                        slot.power.name(),
                        slot.attention.name(),
                        slot.state.name()
                    ),
                );
            }
        }
    }

    fn record_observability_timeline(&mut self) {
        if !self.timeline_checker_recorded {
            if let Some(checker) = self.checker.clone() {
                self.record_event_correlated(
                    "checker.result",
                    "checker",
                    format!(
                        "mode={} status={} violations={}",
                        checker.mode_name(),
                        checker.status(),
                        checker.total()
                    ),
                );
                for (rule, count) in checker.summary().by_rule.iter() {
                    self.record_event_correlated(
                        "checker.rule",
                        "checker",
                        format!("rule={rule} count={count}"),
                    );
                }
                self.timeline_checker_recorded = true;
            }
        }
        if !self.timeline_metrics_recorded {
            if let Some(metrics) = self.metrics.clone() {
                self.record_event_correlated(
                    "metrics.snapshot",
                    "metrics",
                    format!(
                        "digest={} units={} canonical_samples={} observed_samples={}",
                        metrics.canonical_digest(),
                        metrics.unit_count(),
                        metrics.canonical_sample_count(),
                        metrics.observed_sample_count()
                    ),
                );
                self.timeline_metrics_recorded = true;
            }
        }
    }

    fn write_timeline_bundle(&self, run_dir: &RunDir) -> OrchestrationResult<TimelineEvidence> {
        let (text, summary, digest) = {
            let timeline = self.timeline.lock_or_recover();
            (
                timeline.to_jsonl(),
                timeline.summary(),
                timeline.canonical_sha256(),
            )
        };
        run_dir
            .write_timeline(&text)
            .map_err(|error| OrchestrationError::runtime(format!("write timeline: {error}")))?;
        Ok(TimelineEvidence {
            events: summary.events,
            canonical: summary.canonical,
            observed: summary.observed,
            digest,
            truncated: summary.truncated,
        })
    }

    /// Finalize a complete evidence bundle once. Returns `None` without a run
    /// directory.
    pub fn finalize_evidence(&mut self) -> OrchestrationResult<Option<PathBuf>> {
        if self.evidence_complete {
            return Ok(self.evidence_path());
        }
        self.write_evidence(true)
    }

    /// Write a partial/aborted evidence bundle (`complete=false`). A later
    /// complete finalize overwrites it.
    pub fn finalize_partial_evidence(&mut self) -> OrchestrationResult<Option<PathBuf>> {
        if self.evidence_complete {
            return Ok(self.evidence_path());
        }
        self.write_evidence(false)
    }

    fn write_evidence(&mut self, complete: bool) -> OrchestrationResult<Option<PathBuf>> {
        let Some(run_dir) = self.run_dir.clone() else {
            return Ok(None);
        };
        self.capture_runtime_state();
        if self.checker_failed() {
            self.exit_code = if self.exit_code == 0 {
                1
            } else {
                self.exit_code
            };
        }
        self.record_observability_timeline();
        if let Some(metrics) = &self.metrics {
            if let Err(error) = run_dir.write_metrics(&metrics.to_json_pretty()) {
                let message = format!("write metrics: {error}");
                self.evidence_error = Some(message.clone());
                return Err(OrchestrationError::runtime(message));
            }
        }
        if let Some(checker) = &self.checker {
            if let Err(error) = run_dir.write_checker(&checker.to_json_pretty()) {
                let message = format!("write checker: {error}");
                self.evidence_error = Some(message.clone());
                return Err(OrchestrationError::runtime(message));
            }
        }
        let timeline = match self.write_timeline_bundle(&run_dir) {
            Ok(timeline) => timeline,
            Err(error) => {
                let message = error.to_string();
                self.evidence_error = Some(message.clone());
                return Err(OrchestrationError::runtime(message));
            }
        };
        let commands = self
            .command_log
            .iter()
            .map(|command| EvidenceCommandRecord {
                request_id: command.request_id.0,
                name: command.name,
                args: command.args.clone(),
                ok: command.ok,
            })
            .collect();
        let ended_at_unix_ns = now_unix_ns();
        let ips = self.ip.as_ref().and_then(rhetsim_ip::IpSession::evidence);
        let slots = self.slot_evidence_value();
        let input = EvidenceInput {
            label: &self.label,
            metadata: &self.metadata,
            state: state_name(self.state),
            steps: self.step,
            simulated_ns: self.last_sim_ns,
            command_count: self.command_count,
            event_count: self.event_buffer.seq,
            commands,
            complete,
            exit_code: self.exit_code,
            started_at_unix_ns: self.started_at_unix_ns,
            ended_at_unix_ns,
            metrics: self.metrics.as_ref(),
            checker: self.checker.as_ref(),
            timeline: Some(&timeline),
            ips,
            slots,
            boundaries: self.boundaries.clone(),
        };
        match run_dir.write_evidence_bundle(&input) {
            Ok(path) => {
                self.evidence_written = true;
                self.evidence_complete = complete;
                self.evidence_error = None;
                self.push_event(
                    "session.evidence",
                    Audience::User,
                    None,
                    Some(path.display().to_string()),
                );
                Ok(Some(path))
            }
            Err(error) => {
                let message = format!("write evidence: {error}");
                self.evidence_error = Some(message.clone());
                Err(OrchestrationError::runtime(message))
            }
        }
    }

    /// Take the last evidence write error, if any.
    pub fn take_evidence_error(&mut self) -> Option<String> {
        self.evidence_error.take()
    }
}
