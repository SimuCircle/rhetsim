//! A6 evidence schema v1: canonical JSON, SHA-256 digest and report rendering.

use rhetsim_core::digest::sha256_prefixed;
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
    /// Whether the backend is deterministic and replayable.
    pub replayable: bool,
    /// Component pins (sorted by name).
    pub component_pins: BTreeMap<String, String>,
    /// Selected environment values (sorted by name, no absolute paths).
    pub env: BTreeMap<String, String>,
}

impl Default for EvidenceMetadata {
    fn default() -> Self {
        Self {
            manifest_digest: None,
            source: None,
            backend: None,
            seed: 0,
            checker_mode: None,
            run_time_ns: None,
            quantum_ns: None,
            replayable: true,
            component_pins: BTreeMap::new(),
            env: BTreeMap::new(),
        }
    }
}

/// One applied control command recorded in evidence.
#[derive(Clone, Debug)]
pub(crate) struct EvidenceCommand {
    pub(crate) request_id: u64,
    pub(crate) name: &'static str,
    pub(crate) ok: bool,
}

/// One artifact file with its canonical content hash.
///
/// `observed` holds the raw file length/hash when the file also contains
/// non-canonical data (for example observed metric samples).  The canonical
/// fields stay in the evidence digest; raw hashes move under `observed`.
#[derive(Clone, Debug)]
pub(crate) struct ArtifactRecord {
    pub(crate) path: String,
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
    pub(crate) observed: Option<(u64, String)>,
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
}

/// Snapshot of session state handed to the evidence writer.
pub(crate) struct EvidenceInput<'a> {
    pub(crate) label: &'a str,
    pub(crate) metadata: &'a EvidenceMetadata,
    pub(crate) state: &'static str,
    pub(crate) steps: u64,
    pub(crate) simulated_ns: Option<u64>,
    pub(crate) command_count: u64,
    pub(crate) event_count: u64,
    pub(crate) commands: Vec<EvidenceCommand>,
    pub(crate) complete: bool,
    pub(crate) exit_code: i32,
    pub(crate) started_at_unix_ns: u64,
    pub(crate) ended_at_unix_ns: u64,
    pub(crate) metrics: Option<&'a crate::metrics::MetricsBundle>,
    pub(crate) checker: Option<&'a crate::checker::CheckerBundle>,
    pub(crate) timeline: Option<&'a TimelineEvidence>,
    pub(crate) ips: Option<Value>,
    pub(crate) slots: Option<Value>,
}

/// Render deterministic compact canonical JSON with sorted object keys.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

/// SHA-256 digest (`sha256:<hex>`) of the canonical JSON form of `value`.
pub fn canonical_sha256(value: &Value) -> String {
    sha256_prefixed(canonical_json(value).as_bytes())
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => {
            out.push_str(&serde_json::to_string(text).expect("serialize JSON string"))
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(left, _)| *left);
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("serialize JSON key"));
                out.push(':');
                write_canonical(item, out);
            }
            out.push('}');
        }
    }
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

pub(crate) fn report_markdown(input: &EvidenceInput<'_>, artifacts: &[ArtifactRecord]) -> String {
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

pub(crate) fn evidence_json(
    input: &EvidenceInput<'_>,
    artifacts: &[ArtifactRecord],
) -> Result<String, String> {
    let commands: Vec<Value> = input
        .commands
        .iter()
        .map(|command| {
            json!({
                "request_id": command.request_id,
                "name": command.name,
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
    let mut document = json!({
        "schema_version": EVIDENCE_SCHEMA_VERSION,
        "complete": input.complete,
        "replayable": input.metadata.replayable,
        "manifest": {
            "name": input.label,
            "digest": input.metadata.manifest_digest,
            "source": input.metadata.source,
        },
        "replay": {
            "backend": input.metadata.backend,
            "seed": input.metadata.seed,
            "checker_mode": input.metadata.checker_mode,
            "run_time_ns": input.metadata.run_time_ns,
            "quantum_ns": input.metadata.quantum_ns,
            "component_pins": input.metadata.component_pins,
            "env": input.metadata.env,
        },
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
        document["timeline"] = json!({
            "path": "timeline.jsonl",
            "digest": timeline.digest,
            "events": timeline.events,
            "canonical": timeline.canonical,
            "observed": timeline.observed,
        });
    }
    if let Some(ips) = &input.ips {
        document["ips"] = ips.clone();
    }
    if let Some(slots) = &input.slots {
        document["slots"] = slots.clone();
    }
    let digest = canonical_sha256(&document);
    let observed_artifacts: Vec<Value> = artifacts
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

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata() -> EvidenceMetadata {
        let mut metadata = EvidenceMetadata {
            manifest_digest: Some(sha256_prefixed(b"manifest")),
            source: Some("scenario".to_string()),
            backend: Some("platform".to_string()),
            seed: 7,
            checker_mode: Some("off".to_string()),
            run_time_ns: Some(10_000),
            quantum_ns: Some(1_000),
            replayable: true,
            component_pins: BTreeMap::new(),
            env: BTreeMap::new(),
        };
        metadata
            .component_pins
            .insert("rhetsim".to_string(), "abc123".to_string());
        metadata
            .env
            .insert("RHETSIM_BUILD_VERSION".to_string(), "0.1.0".to_string());
        metadata
    }

    fn input<'a>(metadata: &'a EvidenceMetadata) -> EvidenceInput<'a> {
        EvidenceInput {
            label: "demo",
            metadata,
            state: "destroyed",
            steps: 5,
            simulated_ns: Some(40),
            command_count: 1,
            event_count: 2,
            commands: vec![EvidenceCommand {
                request_id: 0,
                name: "status",
                ok: true,
            }],
            complete: true,
            exit_code: 0,
            started_at_unix_ns: 100,
            ended_at_unix_ns: 200,
            metrics: None,
            checker: None,
            timeline: None,
            ips: None,
            slots: None,
        }
    }

    #[test]
    fn canonical_json_sorts_keys_and_is_compact() {
        let value = json!({"b": 1, "a": {"z": true, "c": [1, "x"]}});
        assert_eq!(
            canonical_json(&value),
            r#"{"a":{"c":[1,"x"],"z":true},"b":1}"#
        );
        let digest = canonical_sha256(&value);
        assert!(digest.starts_with("sha256:"));
        assert_eq!(digest.len(), "sha256:".len() + 64);
        assert_eq!(
            digest,
            canonical_sha256(&json!({"a": {"c": [1, "x"], "z": true}, "b": 1}))
        );
    }

    #[test]
    fn evidence_digest_excludes_observed_and_digest_fields() {
        let metadata = metadata();
        let artifacts = [ArtifactRecord {
            path: "logs/guest.log".to_string(),
            bytes: 5,
            sha256: sha256_prefixed(b"hello"),
            observed: None,
        }];
        let text = evidence_json(&input(&metadata), &artifacts).expect("evidence JSON");
        let value: Value = serde_json::from_str(&text).expect("parse evidence");
        assert_eq!(value["schema_version"], json!(1));
        assert_eq!(value["digest_alg"], json!("sha256"));
        assert_eq!(value["complete"], json!(true));
        assert_eq!(value["replayable"], json!(true));
        assert_eq!(
            value["manifest"]["digest"],
            json!(sha256_prefixed(b"manifest"))
        );
        assert_eq!(
            value["artifacts"][0]["sha256"],
            json!(sha256_prefixed(b"hello"))
        );
        assert!(value["observed"]["started_at_unix_ns"].as_u64().is_some());
        let digest = value["digest"].as_str().expect("digest");
        let mut body = value.clone();
        let object = body.as_object_mut().expect("object");
        object.remove("digest");
        object.remove("digest_alg");
        object.remove("observed");
        assert_eq!(digest, canonical_sha256(&body));

        let mut later = input(&metadata);
        later.ended_at_unix_ns = 999;
        let later_text = evidence_json(&later, &artifacts).expect("later evidence");
        let later_value: Value = serde_json::from_str(&later_text).expect("parse later");
        assert_eq!(later_value["digest"], value["digest"]);
    }

    #[test]
    fn partial_evidence_marks_complete_false_and_exit_partial() {
        let metadata = metadata();
        let mut partial = input(&metadata);
        partial.complete = false;
        partial.exit_code = 1;
        let text = evidence_json(&partial, &[]).expect("partial evidence");
        let value: Value = serde_json::from_str(&text).expect("parse partial");
        assert_eq!(value["complete"], json!(false));
        assert_eq!(value["session"]["exit_status"], json!("partial"));
    }

    #[test]
    fn report_is_deterministic_and_lists_artifacts() {
        let metadata = metadata();
        let artifacts = [ArtifactRecord {
            path: "logs/guest.log".to_string(),
            bytes: 5,
            sha256: sha256_prefixed(b"hello"),
            observed: None,
        }];
        let report = report_markdown(&input(&metadata), &artifacts);
        assert!(report.starts_with("# RhetSim evidence report"));
        assert!(report.contains("manifest: `demo`"));
        assert!(report.contains("logs/guest.log"));
        assert!(report.contains(&sha256_prefixed(b"hello")));
        assert_eq!(report, report_markdown(&input(&metadata), &artifacts));
    }
}
