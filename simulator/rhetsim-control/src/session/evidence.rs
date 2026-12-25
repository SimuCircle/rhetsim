//! Evidence and timeline persistence for sessions.

use super::*;
use rhetsim_core::sync::MutexExt;

impl Session {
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
