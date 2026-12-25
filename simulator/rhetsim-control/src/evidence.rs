//! A6 evidence schema v1: canonical JSON, SHA-256 digest and report rendering.

use rhetsim_core::checker::CheckerMode;
use rhetsim_core::digest::{canonical_json as core_canonical_json, sha256_prefixed, JsonValue};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Evidence schema version written by this crate.
pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;
/// Digest algorithm used for canonical evidence and artifact hashes.
pub const EVIDENCE_DIGEST_ALG: &str = "sha256";

/// Replay/runtime metadata attached to a session's evidence bundle.
#[derive(Clone, Debug)]
pub struct EvidenceMetadata {
    /// SHA-256 digest of the canonical manifest/scenario (`sha256:<hex>`).
    pub manifest_digest: Option<String>,
    /// SHA-256 digest of the CLI overrides applied to the manifest, if any.
    pub overrides_digest: Option<String>,
    /// Source kind (`manifest`, `scenario` or `quick`).
    pub source: Option<String>,
    /// Execution route/backend label.
    pub backend: Option<String>,
    /// Replay seed.
    pub seed: u64,
    /// Checker mode (`off`, `warn` or `fail`).
    pub checker_mode: Option<String>,
    /// Requested platform run budget in nanoseconds.
    pub run_time_ns: Option<u64>,
    /// Requested scheduler quantum in nanoseconds.
    pub quantum_ns: Option<u64>,
    /// Requested maximum guest reboot count.
    pub max_reboots: u64,
    /// Whether the backend is deterministic and replayable.
    pub replayable: bool,
    /// Component pins (sorted by name).
    pub component_pins: BTreeMap<String, String>,
    /// Selected environment values (sorted by name, no absolute paths).
    pub env: BTreeMap<String, String>,
}

impl EvidenceMetadata {
    /// Build platform-run metadata with CLI build provenance.
    #[allow(clippy::too_many_arguments)]
    pub fn platform(
        manifest_digest: Option<String>,
        overrides_digest: Option<String>,
        checker_mode: CheckerMode,
        source: Option<&str>,
        seed: u64,
        run_time_ns: Option<u64>,
        quantum_ns: Option<u64>,
        max_reboots: u64,
        replayable: bool,
        build_version: &str,
        build_commit: &str,
        simulator_pin: &str,
    ) -> Self {
        let mut metadata = Self {
            manifest_digest,
            overrides_digest,
            source: source.map(str::to_string),
            backend: Some("platform".to_string()),
            seed,
            checker_mode: Some(checker_mode_name(checker_mode).to_string()),
            run_time_ns,
            quantum_ns,
            max_reboots,
            replayable,
            component_pins: BTreeMap::new(),
            env: BTreeMap::new(),
        };
        metadata
            .component_pins
            .insert("rhetsim".to_string(), build_commit.to_string());
        metadata.env.insert(
            "RHETSIM_BUILD_VERSION".to_string(),
            build_version.to_string(),
        );
        metadata
            .env
            .insert("RHETSIM_BUILD_COMMIT".to_string(), build_commit.to_string());
        metadata.env.insert(
            "RHETSIM_SIMULATOR_PIN".to_string(),
            simulator_pin.to_string(),
        );
        metadata
            .env
            .extend(rhetsim_core::diag::env::evidence_vars());
        metadata
    }
}

/// Stable checker mode label recorded in evidence.
pub fn checker_mode_name(mode: CheckerMode) -> &'static str {
    match mode {
        CheckerMode::Off => "off",
        CheckerMode::Warn => "warn",
        CheckerMode::Fail => "fail",
    }
}

impl Default for EvidenceMetadata {
    fn default() -> Self {
        Self {
            manifest_digest: None,
            overrides_digest: None,
            source: None,
            backend: None,
            seed: 0,
            checker_mode: None,
            run_time_ns: None,
            quantum_ns: None,
            max_reboots: 0,
            replayable: true,
            component_pins: BTreeMap::new(),
            env: BTreeMap::new(),
        }
    }
}

/// One applied control command recorded in evidence.
#[derive(Clone, Debug)]
pub struct EvidenceCommand {
    pub request_id: u64,
    pub name: &'static str,
    pub args: Value,
    pub ok: bool,
}

/// One artifact file with its canonical content hash.
///
/// `observed` holds the raw file length/hash when the file also contains
/// non-canonical data (for example observed metric samples).  The canonical
/// fields stay in the evidence digest; raw hashes move under `observed`.
#[derive(Clone, Debug)]
pub struct ArtifactRecord {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub observed: Option<(u64, String)>,
}

/// Canonical timeline summary embedded in evidence.
#[derive(Clone, Debug)]
pub struct TimelineEvidence {
    /// Total recorded events (canonical + observed).
    pub events: usize,
    /// Canonical event count.
    pub canonical: usize,
    /// Observed event count.
    pub observed: usize,
    /// SHA-256 digest over canonical events (`sha256:<hex>`).
    pub digest: String,
    /// Events dropped after the retention cap was reached.
    pub truncated: u64,
}

/// Snapshot of session state handed to the evidence writer.
pub struct EvidenceInput<'a> {
    pub label: &'a str,
    pub metadata: &'a EvidenceMetadata,
    pub state: &'static str,
    pub steps: u64,
    pub simulated_ns: Option<u64>,
    pub command_count: u64,
    pub event_count: u64,
    pub commands: Vec<EvidenceCommand>,
    pub complete: bool,
    pub exit_code: i32,
    pub started_at_unix_ns: u64,
    pub ended_at_unix_ns: u64,
    pub metrics: Option<&'a crate::metrics::MetricsBundle>,
    pub checker: Option<&'a crate::checker::CheckerBundle>,
    pub timeline: Option<&'a TimelineEvidence>,
    pub ips: Option<Value>,
    pub slots: Option<Value>,
    pub boundaries: Option<Value>,
}

/// Render deterministic compact canonical JSON with sorted object keys.
pub fn canonical_json(value: &Value) -> String {
    core_canonical_json(&json_value(value))
}

fn json_value(value: &Value) -> JsonValue {
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(flag) => JsonValue::Bool(*flag),
        Value::Number(number) => JsonValue::Number(number.to_string()),
        Value::String(text) => JsonValue::String(text.clone()),
        Value::Array(items) => JsonValue::Array(items.iter().map(json_value).collect()),
        Value::Object(map) => JsonValue::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), json_value(item)))
                .collect(),
        ),
    }
}

/// SHA-256 digest (`sha256:<hex>`) of the canonical JSON form of `value`.
pub fn canonical_sha256(value: &Value) -> String {
    sha256_prefixed(canonical_json(value).as_bytes())
}

fn exit_status(complete: bool, exit_code: i32) -> &'static str {
    if !complete {
        "partial"
    } else if exit_code == 0 {
        "ok"
    } else {
        "failed"
    }
}

pub fn report_markdown(input: &EvidenceInput<'_>, artifacts: &[ArtifactRecord]) -> String {
    let status = exit_status(input.complete, input.exit_code);
    let mut out = String::new();
    out.push_str("# RhetSim evidence report\n\n");
    out.push_str(&format!("- manifest: `{}`\n", input.label));
    out.push_str(&format!(
        "- manifest digest: `{}`\n",
        input.metadata.manifest_digest.as_deref().unwrap_or("-")
    ));
    out.push_str(&format!(
        "- source: {}\n",
        input.metadata.source.as_deref().unwrap_or("-")
    ));
    out.push_str(&format!(
        "- backend: {}\n",
        input.metadata.backend.as_deref().unwrap_or("-")
    ));
    out.push_str(&format!("- seed: {}\n", input.metadata.seed));
    out.push_str(&format!(
        "- checker_mode: {}\n",
        input.metadata.checker_mode.as_deref().unwrap_or("-")
    ));
    if let Some(metrics) = input.metrics {
        out.push_str(&format!(
            "- metrics: {} unit(s), {} descriptor(s), {} canonical sample(s), {} observed sample(s) (digest `{}`)\n",
            metrics.unit_count(),
            metrics.descriptor_count(),
            metrics.canonical_sample_count(),
            metrics.observed_sample_count(),
            metrics.canonical_digest()
        ));
    }
    if let Some(checker) = input.checker {
        out.push_str(&format!(
            "- checker: mode {} status **{}** violations {}\n",
            checker.mode_name(),
            checker.status(),
            checker.total()
        ));
    }
    if let Some(timeline) = input.timeline {
        out.push_str(&format!(
            "- timeline: {} event(s) ({} canonical, {} observed) (digest `{}`)\n",
            timeline.events, timeline.canonical, timeline.observed, timeline.digest
        ));
    }
    out.push_str(&format!("- complete: {}\n", input.complete));
    out.push_str(&format!("- replayable: {}\n", input.metadata.replayable));
    out.push_str(&format!("- state: {}\n", input.state));
    out.push_str(&format!("- steps: {}\n", input.steps));
    out.push_str(&format!(
        "- simulated_ns: {}\n",
        input
            .simulated_ns
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    out.push_str(&format!("- exit: {status} (code {})\n", input.exit_code));
    out.push_str(&format!("- commands: {}\n", input.command_count));
    if let Some(ips) = &input.ips {
        let loaded = ips
            .get("loaded")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let packages = ips
            .get("packages")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let audit = ips
            .get("audit")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        out.push_str(&format!(
            "- ips: {packages} package(s), {loaded} loaded, {audit} audit event(s)\n"
        ));
    }
    if let Some(slots) = &input.slots {
        let declared = slots
            .get("current")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let present = slots
            .get("current")
            .and_then(Value::as_array)
            .map_or(0, |items| {
                items
                    .iter()
                    .filter(|slot| slot.get("presence") == Some(&json!("present")))
                    .count()
            });
        let history = slots
            .get("history")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        out.push_str(&format!(
            "- slots: {declared} declared, {present} present, {history} topology event(s)\n"
        ));
    }
    if !input.metadata.component_pins.is_empty() {
        out.push_str("- component_pins:\n");
        for (name, pin) in &input.metadata.component_pins {
            out.push_str(&format!("  - {name}: `{pin}`\n"));
        }
    }
    if !input.metadata.env.is_empty() {
        out.push_str("- env:\n");
        for (name, value) in &input.metadata.env {
            out.push_str(&format!("  - {name}: `{value}`\n"));
        }
    }
    out.push_str("\n## Artifacts\n\n");
    if artifacts.is_empty() {
        out.push_str("- none\n");
    } else {
        out.push_str("| Path | Bytes | SHA-256 |\n|---|---:|---|\n");
        for artifact in artifacts {
            out.push_str(&format!(
                "| `{}` | {} | `{}` |\n",
                artifact.path, artifact.bytes, artifact.sha256
            ));
        }
    }
    out
}

pub fn evidence_json(
    input: &EvidenceInput<'_>,
    artifacts: &[ArtifactRecord],
) -> Result<String, String> {
    evidence_json_with_observed(input, artifacts, &[])
}

/// Render evidence JSON including additional observed-only artifacts (for
/// example host/guest logs under `logs/`) whose bytes and hashes are excluded
/// from the canonical digest but still verifiable by readers.
pub fn evidence_json_with_observed(
    input: &EvidenceInput<'_>,
    artifacts: &[ArtifactRecord],
    observed_only: &[ArtifactRecord],
) -> Result<String, String> {
    let commands: Vec<Value> = input
        .commands
        .iter()
        .map(|command| {
            json!({
                "request_id": command.request_id,
                "name": command.name,
                "args": command.args,
                "ok": command.ok,
            })
        })
        .collect();
    let artifacts_json: Vec<Value> = artifacts
        .iter()
        .map(|artifact| {
            json!({
                "path": artifact.path,
                "bytes": artifact.bytes,
                "sha256": artifact.sha256,
            })
        })
        .collect();
    let status = exit_status(input.complete, input.exit_code);
    let mut replay_json = json!({
        "backend": input.metadata.backend,
        "seed": input.metadata.seed,
        "checker_mode": input.metadata.checker_mode,
        "run_time_ns": input.metadata.run_time_ns,
        "quantum_ns": input.metadata.quantum_ns,
        "max_reboots": input.metadata.max_reboots,
        "component_pins": input.metadata.component_pins,
        "env": input.metadata.env,
    });
    if let Some(digest) = &input.metadata.overrides_digest {
        replay_json["overrides_digest"] = json!(digest);
    }
    let mut document = json!({
        "schema_version": EVIDENCE_SCHEMA_VERSION,
        "complete": input.complete,
        "replayable": input.metadata.replayable,
        "manifest": {
            "name": input.label,
            "digest": input.metadata.manifest_digest,
            "source": input.metadata.source,
        },
        "replay": replay_json,
        "session": {
            "state": input.state,
            "steps": input.steps,
            "simulated_ns": input.simulated_ns,
            "command_count": input.command_count,
            "event_count": input.event_count,
            "exit_code": input.exit_code,
            "exit_status": status,
        },
        "commands": commands,
        "artifacts": artifacts_json,
    });
    if let Some(metrics) = input.metrics {
        document["metrics"] = json!({
            "path": "metrics.json",
            "digest": metrics.canonical_digest(),
            "units": metrics.unit_count(),
            "descriptors": metrics.descriptor_count(),
            "canonical_samples": metrics.canonical_sample_count(),
            "observed_samples": metrics.observed_sample_count(),
        });
    }
    if let Some(checker) = input.checker {
        document["checker"] = json!({
            "path": "checker.json",
            "mode": checker.mode_name(),
            "status": checker.status(),
            "passed": checker.passed(),
            "violations": checker.total(),
            "summary": checker.summary_json(),
        });
    }
    if let Some(timeline) = input.timeline {
        let mut summary = json!({
            "path": "timeline.jsonl",
            "digest": timeline.digest,
            "events": timeline.events,
            "canonical": timeline.canonical,
            "observed": timeline.observed,
        });
        if timeline.truncated > 0 {
            summary["truncated"] = json!(timeline.truncated);
        }
        document["timeline"] = summary;
    }
    if let Some(ips) = &input.ips {
        document["ips"] = ips.clone();
    }
    if let Some(slots) = &input.slots {
        document["slots"] = slots.clone();
    }
    if let Some(boundaries) = &input.boundaries {
        document["boundaries"] = boundaries.clone();
    }
    let digest = canonical_sha256(&document);
    let mut observed_artifacts: Vec<Value> = artifacts
        .iter()
        .filter_map(|artifact| {
            artifact.observed.as_ref().map(|(bytes, sha256)| {
                json!({
                    "path": artifact.path,
                    "bytes": bytes,
                    "sha256": sha256,
                })
            })
        })
        .collect();
    observed_artifacts.extend(observed_only.iter().map(|artifact| {
        json!({
            "path": artifact.path,
            "bytes": artifact.bytes,
            "sha256": artifact.sha256,
        })
    }));
    observed_artifacts.sort_by(|left, right| {
        left["path"]
            .as_str()
            .unwrap_or("")
            .cmp(right["path"].as_str().unwrap_or(""))
    });
    let mut observed = json!({
        "host": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        },
        "started_at_unix_ns": input.started_at_unix_ns,
        "ended_at_unix_ns": input.ended_at_unix_ns,
        "elapsed_host_ns": input
            .ended_at_unix_ns
            .saturating_sub(input.started_at_unix_ns),
    });
    if !observed_artifacts.is_empty() {
        observed["artifacts"] = Value::Array(observed_artifacts);
    }
    let object = document
        .as_object_mut()
        .ok_or_else(|| "evidence document is not an object".to_string())?;
    object.insert("digest_alg".to_string(), json!(EVIDENCE_DIGEST_ALG));
    object.insert("digest".to_string(), json!(digest));
    object.insert("observed".to_string(), observed);
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("serialize evidence: {error}"))?;
    text.push('\n');
    Ok(text)
}
