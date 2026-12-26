//! Deterministic replay v1 (A6 RP1): evidence loading and canonical comparison.
//!
//! Replay v1 reruns the same scenario/manifest, config, seed, backend and
//! checker mode, then compares the canonical evidence digest and the
//! canonical timeline events. Observed events and host timestamps do not take
//! part in either comparison.

use crate::command::Audience;
use crate::evidence::{canonical_json, canonical_sha256};
use rhetsim_core::digest::sha256_prefixed;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path};

/// Replay evidence schema version.
pub const REPLAY_SCHEMA_VERSION: u32 = 1;

/// Replay/evidence loading failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayError {
    /// File-system error.
    Io(String),
    /// Malformed evidence or timeline JSON.
    Parse(String),
    /// Canonical digest mismatch in the evidence or timeline artifact.
    Integrity(String),
    /// Unsupported replay input.
    Unsupported(String),
}

impl std::fmt::Display for ReplayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "{message}"),
            Self::Parse(message) => write!(formatter, "{message}"),
            Self::Integrity(message) => write!(formatter, "{message}"),
            Self::Unsupported(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for ReplayError {}

/// One canonical timeline event parsed for comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayEvent {
    /// Event id.
    pub id: u64,
    /// Monotonic sequence (same as id in the current timeline schema).
    pub seq: u64,
    /// Session step.
    pub step: u64,
    /// Simulation time in ns.
    pub time_ns: u64,
    /// Domain-local time in ns.
    pub domain_time_ns: u64,
    /// Clock domain name.
    pub domain: String,
    /// Event kind.
    pub kind: String,
    /// Parent/cause event id.
    pub cause: Option<u64>,
    /// Correlation id.
    pub correlation_id: Option<String>,
    /// Whether the event is observed (never present in canonical lists).
    pub observed: bool,
    /// Event detail.
    pub detail: String,
}

impl ReplayEvent {
    /// Canonical JSON object for the event.
    pub fn to_value(&self) -> Value {
        json!({
            "cause": self.cause,
            "correlation_id": self.correlation_id,
            "detail": self.detail,
            "domain": self.domain,
            "domain_time_ns": self.domain_time_ns,
            "id": self.id,
            "kind": self.kind,
            "observed": self.observed,
            "parent_id": self.cause,
            "seq": self.seq,
            "step": self.step,
            "time_ns": self.time_ns,
        })
    }

    /// One line of the canonical timeline material.
    fn canonical_line(&self) -> String {
        canonical_json(&self.to_value())
    }

    /// Field value used in first-divergence reports.
    pub fn field_value(&self, field: &str) -> Value {
        match field {
            "id" => json!(self.id),
            "seq" => json!(self.seq),
            "step" => json!(self.step),
            "time_ns" => json!(self.time_ns),
            "domain_time_ns" => json!(self.domain_time_ns),
            "domain" => json!(self.domain),
            "kind" => json!(self.kind),
            "cause" => json!(self.cause),
            "correlation_id" => json!(self.correlation_id),
            "observed" => json!(self.observed),
            "detail" => json!(self.detail),
            _ => Value::Null,
        }
    }
}

/// One control command recorded in the canonical timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayCommand {
    /// Step at which the command was applied.
    pub step: u64,
    /// Original control request id.
    pub request_id: u64,
    /// Command name.
    pub name: String,
    /// Audience channel that submitted the command.
    pub audience: Audience,
    /// Recorded JSON command arguments.
    pub args: Value,
}

/// Percent-encode canonical JSON command arguments for the canonical
/// `control.command` timeline detail token.
pub fn encode_command_args(args: &Value) -> String {
    let json = canonical_json(args);
    let mut encoded = String::with_capacity(json.len());
    for byte in json.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Decode a percent-encoded command-argument token back to JSON.
pub fn decode_command_args(encoded: &str) -> Result<Value, ReplayError> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = bytes
                    .get(index + 1..index + 3)
                    .ok_or_else(|| ReplayError::Parse("truncated command args escape".into()))?;
                let text = std::str::from_utf8(hex)
                    .map_err(|_| ReplayError::Parse("invalid command args escape".into()))?;
                let value = u8::from_str_radix(text, 16)
                    .map_err(|_| ReplayError::Parse("invalid command args escape".into()))?;
                decoded.push(value);
                index += 3;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    let text = String::from_utf8(decoded)
        .map_err(|_| ReplayError::Parse("command args are not valid UTF-8".into()))?;
    serde_json::from_str(&text)
        .map_err(|error| ReplayError::Parse(format!("parse command args JSON: {error}")))
}

/// Parsed replay input from an evidence bundle.
#[derive(Clone, Debug)]
pub struct ReplayEvidence {
    /// Evidence schema version.
    pub schema_version: u32,
    /// Whether the evidence run finished (`complete`).
    pub complete: bool,
    /// Whether the run declared itself deterministic/replayable.
    pub replayable: bool,
    /// Manifest name.
    pub manifest_name: String,
    /// Canonical manifest/scenario digest after CLI overrides.
    pub manifest_digest: Option<String>,
    /// Digest of the CLI overrides applied to the manifest, if any.
    pub overrides_digest: Option<String>,
    /// Source kind (`manifest`, `scenario`, `quick`).
    pub source: Option<String>,
    /// Execution backend label.
    pub backend: Option<String>,
    /// Replay seed.
    pub seed: u64,
    /// Checker mode name.
    pub checker_mode: Option<String>,
    /// Requested run budget in ns.
    pub run_time_ns: Option<u64>,
    /// Requested scheduler quantum in ns.
    pub quantum_ns: Option<u64>,
    /// Requested maximum guest reboot count.
    pub max_reboots: u64,
    /// Component pins.
    pub component_pins: BTreeMap<String, String>,
    /// Selected environment values.
    pub env: BTreeMap<String, String>,
    /// Canonical evidence digest.
    pub evidence_digest: String,
    /// Canonical timeline digest.
    pub timeline_digest: Option<String>,
    /// Canonical timeline events sorted by `(step, seq)`.
    pub timeline_events: Vec<ReplayEvent>,
    /// Whether `timeline.jsonl` was present in the bundle.
    pub timeline_present: bool,
    /// Session step count.
    pub session_steps: u64,
    /// Session simulated time in ns.
    pub session_simulated_ns: Option<u64>,
    /// Control commands to replay, in canonical event order.
    pub commands: Vec<ReplayCommand>,
}

impl ReplayEvidence {
    /// Load and validate one evidence bundle.
    pub fn load(path: &Path) -> Result<Self, ReplayError> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            ReplayError::Io(format!("read evidence '{}': {error}", path.display()))
        })?;
        let document: Value = serde_json::from_str(&text).map_err(|error| {
            ReplayError::Parse(format!("parse evidence '{}': {error}", path.display()))
        })?;
        let object = document
            .as_object()
            .ok_or_else(|| ReplayError::Parse("evidence document is not an object".to_string()))?;
        let schema_version = object
            .get("schema_version")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        if schema_version != REPLAY_SCHEMA_VERSION {
            return Err(ReplayError::Unsupported(format!(
                "unsupported evidence schema_version {schema_version} (expected {REPLAY_SCHEMA_VERSION})"
            )));
        }
        let digest_alg = object
            .get("digest_alg")
            .and_then(Value::as_str)
            .unwrap_or("");
        if digest_alg != "sha256" {
            return Err(ReplayError::Unsupported(format!(
                "unsupported evidence digest_alg '{digest_alg}' (expected sha256)"
            )));
        }
        let evidence_digest = object
            .get("digest")
            .and_then(Value::as_str)
            .ok_or_else(|| ReplayError::Parse("evidence is missing digest".to_string()))?
            .to_string();
        let mut body = document.clone();
        if let Some(body_object) = body.as_object_mut() {
            body_object.remove("digest");
            body_object.remove("digest_alg");
            body_object.remove("observed");
        }
        let computed = canonical_sha256(&body);
        if computed != evidence_digest {
            return Err(ReplayError::Integrity(format!(
                "evidence canonical digest mismatch: recorded {evidence_digest}, computed {computed}"
            )));
        }

        let complete = object
            .get("complete")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let replayable = object
            .get("replayable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Partial or non-replayable evidence is skipped by the caller, so its
        // bundle artifacts may legitimately be absent; only replayable,
        // complete bundles need full artifact verification.
        if complete && replayable {
            verify_artifacts(&document, path)?;
        }
        let manifest = object.get("manifest").and_then(Value::as_object);
        let manifest_name = manifest
            .and_then(|manifest| manifest.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let manifest_digest = manifest
            .and_then(|manifest| manifest.get("digest"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let source = manifest
            .and_then(|manifest| manifest.get("source"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let replay = object.get("replay").and_then(Value::as_object);
        let overrides_digest = replay
            .and_then(|replay| replay.get("overrides_digest"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let backend = replay
            .and_then(|replay| replay.get("backend"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let seed = replay
            .and_then(|replay| replay.get("seed"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let checker_mode = replay
            .and_then(|replay| replay.get("checker_mode"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let run_time_ns = replay
            .and_then(|replay| replay.get("run_time_ns"))
            .and_then(Value::as_u64);
        let quantum_ns = replay
            .and_then(|replay| replay.get("quantum_ns"))
            .and_then(Value::as_u64);
        let max_reboots = replay
            .and_then(|replay| replay.get("max_reboots"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let component_pins = string_map(replay.and_then(|replay| replay.get("component_pins")));
        let env = string_map(replay.and_then(|replay| replay.get("env")));
        let session = object.get("session").and_then(Value::as_object);
        let session_steps = session
            .and_then(|session| session.get("steps"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let session_simulated_ns = session
            .and_then(|session| session.get("simulated_ns"))
            .and_then(Value::as_u64);
        let timeline_summary = object.get("timeline").and_then(Value::as_object);
        let timeline_rel = timeline_summary
            .and_then(|timeline| timeline.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("timeline.jsonl");
        let summary_digest = timeline_summary
            .and_then(|timeline| timeline.get("digest"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let timeline_relative = safe_artifact_path(timeline_rel)?;
        let timeline_path = path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(timeline_relative);

        let mut timeline_present = false;
        let mut timeline_digest = summary_digest.clone();
        let mut timeline_events = Vec::new();
        if timeline_path.is_file() {
            timeline_present = true;
            let timeline_text = std::fs::read_to_string(&timeline_path).map_err(|error| {
                ReplayError::Io(format!(
                    "read timeline '{}': {error}",
                    timeline_path.display()
                ))
            })?;
            let mut lines = timeline_text.lines();
            let header_text = lines
                .next()
                .ok_or_else(|| ReplayError::Parse("timeline file is empty".to_string()))?;
            let header: Value = serde_json::from_str(header_text)
                .map_err(|error| ReplayError::Parse(format!("parse timeline header: {error}")))?;
            let header_seed = header
                .get("seed")
                .and_then(Value::as_u64)
                .ok_or_else(|| ReplayError::Parse("timeline header is missing seed".to_string()))?;
            if header_seed != seed {
                return Err(ReplayError::Integrity(format!(
                    "timeline seed {header_seed} does not match evidence replay seed {seed}"
                )));
            }
            let mut all_events = Vec::new();
            for line in lines {
                if line.trim().is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(line).map_err(|error| {
                    ReplayError::Parse(format!("parse timeline event: {error}"))
                })?;
                all_events.push(parse_event(&value)?);
            }
            timeline_events = all_events
                .iter()
                .filter(|event| !event.observed)
                .cloned()
                .collect();
            timeline_events.sort_by_key(|event| (event.step, event.seq));
            let computed_timeline_digest = timeline_sha256(header_seed, &timeline_events);
            if let Some(expected) = header.get("canonical_digest").and_then(Value::as_str) {
                if expected != computed_timeline_digest {
                    return Err(ReplayError::Integrity(format!(
                        "timeline canonical digest mismatch: recorded {expected}, computed {computed_timeline_digest}"
                    )));
                }
            }
            if let Some(expected) = summary_digest.as_deref() {
                if expected != computed_timeline_digest {
                    return Err(ReplayError::Integrity(format!(
                        "evidence timeline digest mismatch: recorded {expected}, computed {computed_timeline_digest}"
                    )));
                }
            }
            timeline_digest = Some(computed_timeline_digest);
        }
        let commands = parse_commands(&timeline_events)?;

        Ok(Self {
            schema_version,
            complete,
            replayable,
            manifest_name,
            manifest_digest,
            overrides_digest,
            source,
            backend,
            seed,
            checker_mode,
            run_time_ns,
            quantum_ns,
            max_reboots,
            component_pins,
            env,
            evidence_digest,
            timeline_digest,
            timeline_events,
            timeline_present,
            session_steps,
            session_simulated_ns,
            commands,
        })
    }

    /// Reason replay must be skipped, if any.
    pub fn skip_reason(&self) -> Option<String> {
        if !self.complete {
            return Some(
                "evidence is partial (complete=false); replay requires complete evidence"
                    .to_string(),
            );
        }
        if !self.replayable {
            return Some(
                "evidence is not replayable (replayable=false; KVM/host-driven/MTTCG runs are not replayable)"
                    .to_string(),
            );
        }
        None
    }
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(object) = value.and_then(Value::as_object) {
        for (key, value) in object {
            if let Some(text) = value.as_str() {
                map.insert(key.clone(), text.to_string());
            }
        }
    }
    map
}

fn optional_u64(value: &Value, key: &str) -> Result<Option<u64>, ReplayError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            ReplayError::Parse(format!("timeline event field '{key}' is not a number"))
        }),
    }
}

fn parse_event(value: &Value) -> Result<ReplayEvent, ReplayError> {
    let id = value
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| ReplayError::Parse("timeline event is missing id".to_string()))?;
    let seq = value.get("seq").and_then(Value::as_u64).unwrap_or(id);
    let step = value.get("step").and_then(Value::as_u64).unwrap_or(0);
    let time_ns = value.get("time_ns").and_then(Value::as_u64).unwrap_or(0);
    let domain_time_ns = value
        .get("domain_time_ns")
        .and_then(Value::as_u64)
        .unwrap_or(time_ns);
    let domain = value
        .get("domain")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let kind = value
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cause = optional_u64(value, "cause")?.or(optional_u64(value, "parent_id")?);
    let correlation_id = value
        .get("correlation_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let observed = value
        .get("observed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let detail = value
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(ReplayEvent {
        id,
        seq,
        step,
        time_ns,
        domain_time_ns,
        domain,
        kind,
        cause,
        correlation_id,
        observed,
        detail,
    })
}

/// Canonical SHA-256 of a timeline seed and canonical event list.
pub fn timeline_sha256(seed: u64, canonical_events: &[ReplayEvent]) -> String {
    let mut material = format!("seed={seed}\n");
    for event in canonical_events {
        material.push_str(&event.canonical_line());
        material.push('\n');
    }
    sha256_prefixed(material.as_bytes())
}

fn parse_control_command_fields(detail: &str) -> Option<(&str, &str, &str, Option<&str>)> {
    // Canonical detail format:
    //   request_id=<id> name=<name> audience=<aud> args=<encoded>
    // Command names may contain spaces (``ip list``, ``slot plug``,
    // ``component add``), so delimit on the following key, not whitespace.
    let rest = detail.strip_prefix("request_id=")?;
    let (request_id, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix("name=")?;
    let (name, rest) = rest.split_once(" audience=")?;
    let (audience, args) = match rest.split_once(" args=") {
        Some((audience, args)) => (audience, Some(args)),
        None => (rest.trim_end(), None),
    };
    Some((request_id, name, audience, args))
}

fn parse_commands(events: &[ReplayEvent]) -> Result<Vec<ReplayCommand>, ReplayError> {
    let mut commands = Vec::new();
    for event in events
        .iter()
        .filter(|event| event.kind == "control.command")
    {
        let (request_id, name, audience, args) = parse_control_command_fields(&event.detail)
            .ok_or_else(|| {
                ReplayError::Parse(format!(
                    "control.command event {} has malformed detail '{}'",
                    event.id, event.detail
                ))
            })?;
        let request_id = request_id.parse::<u64>().map_err(|_| {
            ReplayError::Parse(format!(
                "control.command event {} is missing request_id",
                event.id
            ))
        })?;
        if name.is_empty() {
            return Err(ReplayError::Parse(format!(
                "control.command event {} is missing name",
                event.id
            )));
        }
        let audience = match audience {
            "user" => Audience::User,
            "dev" => Audience::Dev,
            other => {
                return Err(ReplayError::Parse(format!(
                    "control.command event {} has invalid audience {other:?}",
                    event.id
                )))
            }
        };
        let args = match args {
            Some(encoded) => decode_command_args(encoded)?,
            None => Value::Null,
        };
        commands.push(ReplayCommand {
            step: event.step,
            request_id,
            name: name.to_string(),
            audience,
            args,
        });
    }
    Ok(commands)
}

fn safe_artifact_path(relative: &str) -> Result<&Path, ReplayError> {
    let path = Path::new(relative);
    if relative.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(ReplayError::Integrity(format!(
            "evidence artifact path '{relative}' escapes the bundle"
        )));
    }
    Ok(path)
}

fn verify_artifacts(document: &Value, evidence_path: &Path) -> Result<(), ReplayError> {
    let root = evidence_path.parent().unwrap_or_else(|| Path::new("."));
    let observed_object = document
        .get("observed")
        .ok_or_else(|| ReplayError::Parse("evidence is missing observed section".into()))?
        .as_object()
        .ok_or_else(|| ReplayError::Parse("evidence observed section is not an object".into()))?;
    let mut observed_paths = BTreeMap::new();
    match observed_object.get("artifacts") {
        None | Some(Value::Null) => {}
        Some(Value::Array(entries)) => {
            for entry in entries {
                let relative = entry.get("path").and_then(Value::as_str).ok_or_else(|| {
                    ReplayError::Parse("observed artifact is missing path".into())
                })?;
                let relative_path = safe_artifact_path(relative)?;
                let bytes = entry.get("bytes").and_then(Value::as_u64).ok_or_else(|| {
                    ReplayError::Parse(format!("observed artifact '{relative}' is missing bytes"))
                })?;
                let sha = entry.get("sha256").and_then(Value::as_str).ok_or_else(|| {
                    ReplayError::Parse(format!("observed artifact '{relative}' is missing sha256"))
                })?;
                let data = std::fs::read(root.join(relative_path)).map_err(|error| {
                    ReplayError::Integrity(format!("observed artifact '{relative}': {error}"))
                })?;
                if data.len() as u64 != bytes || sha256_prefixed(&data) != sha {
                    return Err(ReplayError::Integrity(format!(
                        "observed artifact '{relative}' size/sha256 mismatch"
                    )));
                }
                observed_paths.insert(relative.to_string(), ());
            }
        }
        Some(_) => {
            return Err(ReplayError::Parse(
                "evidence observed.artifacts is not a list".into(),
            ));
        }
    }
    // Every file under logs/ is an observed bundle artifact and must be
    // listed in evidence; an unlisted log means the observed section was
    // stripped or a stale file leaked into the bundle.
    let logs = root.join("logs");
    if logs.is_dir() {
        let mut files = Vec::new();
        collect_observed_logs(&logs, &logs, &mut files)?;
        for relative in files {
            let key = format!("logs/{relative}");
            if !observed_paths.contains_key(&key) {
                return Err(ReplayError::Integrity(format!(
                    "observed artifact '{key}' is not recorded in evidence"
                )));
            }
        }
    }
    let agents = document
        .get("artifacts")
        .and_then(Value::as_array)
        .ok_or_else(|| ReplayError::Parse("evidence is missing artifacts list".into()))?;
    for artifact in agents {
        let relative = artifact
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ReplayError::Parse("evidence artifact is missing path".into()))?;
        let relative_path = safe_artifact_path(relative)?;
        let bytes = artifact
            .get("bytes")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ReplayError::Parse(format!("evidence artifact '{relative}' is missing bytes"))
            })?;
        let sha = artifact
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ReplayError::Parse(format!("evidence artifact '{relative}' is missing sha256"))
            })?;
        let data = std::fs::read(root.join(relative_path)).map_err(|error| {
            ReplayError::Integrity(format!("evidence artifact '{relative}': {error}"))
        })?;
        let raw_matches = data.len() as u64 == bytes && sha256_prefixed(&data) == sha;
        if raw_matches {
            continue;
        }
        let canonical = match relative {
            "timeline.jsonl" => crate::run_dir::canonical_timeline_artifact(&data),
            "metrics.json" => serde_json::from_slice::<Value>(&data)
                .ok()
                .filter(crate::metrics::has_observed_samples)
                .and_then(|value| crate::metrics::canonical_artifact_bytes(&value)),
            _ => None,
        };
        if let Some((canonical_bytes, canonical_sha)) = canonical {
            if canonical_bytes == bytes && canonical_sha == sha {
                continue;
            }
        }
        return Err(ReplayError::Integrity(format!(
            "evidence artifact '{relative}' size/sha256 mismatch"
        )));
    }
    Ok(())
}

fn collect_observed_logs(
    root: &Path,
    dir: &Path,
    out: &mut Vec<String>,
) -> Result<(), ReplayError> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        ReplayError::Integrity(format!("read observed logs '{}': {error}", dir.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            ReplayError::Integrity(format!("read observed logs '{}': {error}", dir.display()))
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| {
            ReplayError::Integrity(format!("stat observed log '{}': {error}", path.display()))
        })?;
        if file_type.is_dir() {
            collect_observed_logs(root, &path, out)?;
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if !relative.ends_with(".tmp") {
                out.push(relative);
            }
        }
    }
    out.sort();
    Ok(())
}

/// First canonical divergence between expected and actual replay output.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayDiff {
    /// Divergence category (`replay_input`, `timeline_event`,
    /// `timeline_length`, `timeline_digest`, `evidence_digest`).
    pub kind: String,
    /// Diverging field, when the divergence is inside an event or input.
    pub field: Option<String>,
    /// Canonical event index, when applicable.
    pub index: Option<usize>,
    /// Expected value.
    pub expected: Value,
    /// Actual value.
    pub actual: Value,
    /// Human-readable summary.
    pub message: String,
}

impl ReplayDiff {
    /// JSON representation used in replay reports.
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "field": self.field,
            "index": self.index,
            "expected": self.expected,
            "actual": self.actual,
            "message": self.message,
        })
    }
}

/// Result of comparing an expected evidence bundle with a replay run.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayComparison {
    /// Overall replay match.
    pub matched: bool,
    /// Canonical evidence digest match.
    pub digest_match: bool,
    /// Canonical timeline event match.
    pub timeline_match: bool,
    /// Expected canonical evidence digest.
    pub expected_digest: String,
    /// Actual canonical evidence digest.
    pub actual_digest: String,
    /// Expected canonical timeline digest.
    pub expected_timeline_digest: Option<String>,
    /// Actual canonical timeline digest.
    pub actual_timeline_digest: Option<String>,
    /// Expected canonical event count.
    pub expected_events: usize,
    /// Actual canonical event count.
    pub actual_events: usize,
    /// First canonical divergence, if any.
    pub first_divergence: Option<ReplayDiff>,
}

impl ReplayComparison {
    /// JSON representation used in reports.
    pub fn to_json(&self) -> Value {
        json!({
            "matched": self.matched,
            "status": if self.matched { "matched" } else { "mismatch" },
            "digest_match": self.digest_match,
            "timeline_match": self.timeline_match,
            "expected_digest": self.expected_digest,
            "actual_digest": self.actual_digest,
            "expected_timeline_digest": self.expected_timeline_digest,
            "actual_timeline_digest": self.actual_timeline_digest,
            "events": {
                "expected": self.expected_events,
                "actual": self.actual_events,
            },
            "first_divergence": self.first_divergence.as_ref().map(ReplayDiff::to_json),
        })
    }

    /// Human-readable first-divergence summary.
    pub fn mismatch_message(&self) -> String {
        match &self.first_divergence {
            Some(diff) => format!(
                "replay mismatch: {}; expected digest {}, actual digest {}",
                diff.message, self.expected_digest, self.actual_digest
            ),
            None => format!(
                "replay mismatch: expected digest {}, actual digest {}",
                self.expected_digest, self.actual_digest
            ),
        }
    }
}

fn input_values(evidence: &ReplayEvidence, field: &str) -> Value {
    match field {
        "manifest_digest" => json!(evidence.manifest_digest),
        "overrides_digest" => json!(evidence.overrides_digest),
        "manifest_name" => json!(evidence.manifest_name),
        "source" => json!(evidence.source),
        "backend" => json!(evidence.backend),
        "seed" => json!(evidence.seed),
        "checker_mode" => json!(evidence.checker_mode),
        "run_time_ns" => json!(evidence.run_time_ns),
        "quantum_ns" => json!(evidence.quantum_ns),
        "component_pins" => json!(evidence.component_pins),
        "env" => json!(evidence.env),
        _ => Value::Null,
    }
}

const INPUT_FIELDS: &[&str] = &[
    "manifest_digest",
    "overrides_digest",
    "manifest_name",
    "source",
    "backend",
    "seed",
    "checker_mode",
    "run_time_ns",
    "quantum_ns",
    "component_pins",
    "env",
];

/// Compare expected and actual evidence bundles.
pub fn compare(expected: &ReplayEvidence, actual: &ReplayEvidence) -> ReplayComparison {
    let mut first_divergence = None;
    for field in INPUT_FIELDS {
        let expected_value = input_values(expected, field);
        let actual_value = input_values(actual, field);
        if expected_value != actual_value {
            first_divergence = Some(ReplayDiff {
                kind: "replay_input".to_string(),
                field: Some((*field).to_string()),
                index: None,
                expected: expected_value.clone(),
                actual: actual_value.clone(),
                message: format!(
                    "replay input '{field}' differs: expected {expected_value}, actual {actual_value}"
                ),
            });
            break;
        }
    }

    let mut timeline_match = expected.timeline_events.len() == actual.timeline_events.len();
    if first_divergence.is_none() {
        for (index, (expected_event, actual_event)) in expected
            .timeline_events
            .iter()
            .zip(actual.timeline_events.iter())
            .enumerate()
        {
            if expected_event == actual_event {
                continue;
            }
            let mut field_name = None;
            for field in [
                "id",
                "seq",
                "step",
                "time_ns",
                "domain_time_ns",
                "domain",
                "kind",
                "cause",
                "correlation_id",
                "observed",
                "detail",
            ] {
                let expected_value = expected_event.field_value(field);
                let actual_value = actual_event.field_value(field);
                if expected_value != actual_value {
                    field_name = Some((field, expected_value, actual_value));
                    break;
                }
            }
            let (field, expected_value, actual_value) =
                field_name.unwrap_or(("event", expected_event.to_value(), actual_event.to_value()));
            first_divergence = Some(ReplayDiff {
                kind: "timeline_event".to_string(),
                field: Some(field.to_string()),
                index: Some(index),
                expected: expected_value.clone(),
                actual: actual_value.clone(),
                message: format!(
                    "first divergence at canonical event #{index} (step={}, kind={}): field '{field}' differs: expected {expected_value}, actual {actual_value}",
                    expected_event.step, expected_event.kind
                ),
            });
            timeline_match = false;
            break;
        }
        if first_divergence.is_none() && !timeline_match {
            let index = expected
                .timeline_events
                .len()
                .min(actual.timeline_events.len());
            let expected_event = expected
                .timeline_events
                .get(index)
                .map(ReplayEvent::to_value)
                .unwrap_or(Value::Null);
            let actual_event = actual
                .timeline_events
                .get(index)
                .map(ReplayEvent::to_value)
                .unwrap_or(Value::Null);
            first_divergence = Some(ReplayDiff {
                kind: "timeline_length".to_string(),
                field: Some("length".to_string()),
                index: Some(index),
                expected: expected_event.clone(),
                actual: actual_event.clone(),
                message: format!(
                    "timeline length mismatch at event #{index}: expected {} canonical events, actual {} (expected {expected_event}, actual {actual_event})",
                    expected.timeline_events.len(),
                    actual.timeline_events.len()
                ),
            });
        }
    } else {
        timeline_match = expected.timeline_events == actual.timeline_events;
    }

    let digest_match = expected.evidence_digest == actual.evidence_digest;
    let timeline_digest_match = expected.timeline_digest == actual.timeline_digest;
    if first_divergence.is_none() && !timeline_digest_match {
        first_divergence = Some(ReplayDiff {
            kind: "timeline_digest".to_string(),
            field: Some("timeline.digest".to_string()),
            index: None,
            expected: json!(expected.timeline_digest),
            actual: json!(actual.timeline_digest),
            message: format!(
                "canonical timeline digest differs: expected {:?}, actual {:?}",
                expected.timeline_digest, actual.timeline_digest
            ),
        });
        timeline_match = false;
    }
    if first_divergence.is_none() && !digest_match {
        first_divergence = Some(ReplayDiff {
            kind: "evidence_digest".to_string(),
            field: Some("digest".to_string()),
            index: None,
            expected: json!(expected.evidence_digest),
            actual: json!(actual.evidence_digest),
            message: format!(
                "canonical evidence digest differs: expected {}, actual {} (canonical timeline events match)",
                expected.evidence_digest, actual.evidence_digest
            ),
        });
    }
    let matched = digest_match && timeline_match && first_divergence.is_none();
    ReplayComparison {
        matched,
        digest_match,
        timeline_match,
        expected_digest: expected.evidence_digest.clone(),
        actual_digest: actual.evidence_digest.clone(),
        expected_timeline_digest: expected.timeline_digest.clone(),
        actual_timeline_digest: actual.timeline_digest.clone(),
        expected_events: expected.timeline_events.len(),
        actual_events: actual.timeline_events.len(),
        first_divergence,
    }
}
