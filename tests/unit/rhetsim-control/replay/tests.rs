use rhetsim_control::command::Audience;
use rhetsim_control::evidence::canonical_sha256;
use rhetsim_control::replay::*;
use rhetsim_core::digest::sha256_prefixed;
use rhetsim_core::time::{ClockDomain, Timeline};
use serde_json::json;
use serde_json::Value;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-replay-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_bundle(dir: &Path, seed: u64, detail: &str, complete: bool, replayable: bool) -> PathBuf {
    let mut timeline = Timeline::new(seed);
    timeline.set_step(1);
    let command = timeline.record_correlated(
        10,
        ClockDomain::Sim,
        "control.command",
        "cmd-0",
        "request_id=0 name=shutdown audience=user",
    );
    timeline
        .record_caused_correlated(
            command,
            20,
            ClockDomain::Sim,
            "session.state",
            "cmd-0",
            detail,
        )
        .unwrap();
    timeline.record_observed(25, ClockDomain::Host, "host.sample", "host=x");
    let timeline_text = timeline.to_jsonl();
    let timeline_path = dir.join("timeline.jsonl");
    std::fs::write(&timeline_path, &timeline_text).unwrap();
    let timeline_sha = sha256_prefixed(timeline_text.as_bytes());
    let mut document = json!({
        "schema_version": 1,
        "complete": complete,
        "replayable": replayable,
        "manifest": {
            "name": "demo",
            "digest": "sha256:manifest",
            "source": "scenario",
        },
        "replay": {
            "backend": "platform",
            "seed": seed,
            "checker_mode": "off",
            "run_time_ns": 1000,
            "quantum_ns": 100,
            "component_pins": {"rhetsim": "abc"},
            "env": {"RHETSIM_BUILD_VERSION": "0.1.0"},
        },
        "session": {
            "state": "destroyed",
            "steps": 2,
            "simulated_ns": 200,
            "command_count": 1,
            "event_count": 1,
            "exit_code": 0,
            "exit_status": "ok",
        },
        "commands": [{"request_id": 0, "name": "shutdown", "ok": true}],
        "artifacts": [{"path": "timeline.jsonl", "bytes": timeline_text.len(), "sha256": timeline_sha}],
        "timeline": {
            "path": "timeline.jsonl",
            "digest": timeline.canonical_sha256(),
            "events": timeline.len(),
            "canonical": timeline.canonical_events().len(),
            "observed": timeline.observed_events().len(),
        },
    });
    let digest = canonical_sha256(&document);
    let object = document.as_object_mut().unwrap();
    object.insert("digest_alg".to_string(), json!("sha256"));
    object.insert("digest".to_string(), json!(digest));
    object.insert("observed".to_string(), json!({"host": "x"}));
    let path = dir.join("evidence.json");
    std::fs::write(&path, serde_json::to_string_pretty(&document).unwrap()).unwrap();
    path
}

#[test]
fn loads_evidence_and_compares_canonical_timeline() {
    let dir = temp_dir("load");
    let path = write_bundle(&dir, 7, "state=destroyed", true, true);
    let expected = ReplayEvidence::load(&path).expect("load evidence");
    assert!(expected.complete);
    assert!(expected.replayable);
    assert_eq!(expected.seed, 7);
    assert_eq!(expected.session_steps, 2);
    assert_eq!(expected.run_time_ns, Some(1000));
    assert_eq!(expected.quantum_ns, Some(100));
    assert_eq!(expected.timeline_events.len(), 2);
    assert_eq!(expected.commands.len(), 1);
    assert_eq!(expected.commands[0].name, "shutdown");
    assert_eq!(expected.commands[0].audience, Audience::User);
    assert!(expected.skip_reason().is_none());

    let comparison = compare(&expected, &expected.clone());
    assert!(comparison.matched);
    assert!(comparison.digest_match);
    assert!(comparison.timeline_match);
    assert!(comparison.first_divergence.is_none());
    assert_eq!(comparison.expected_events, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn first_divergence_reports_event_field_and_length() {
    let dir_a = temp_dir("diff-a");
    let dir_b = temp_dir("diff-b");
    let expected =
        ReplayEvidence::load(&write_bundle(&dir_a, 7, "state=destroyed", true, true)).unwrap();
    let changed =
        ReplayEvidence::load(&write_bundle(&dir_b, 7, "state=stopped", true, true)).unwrap();
    let comparison = compare(&expected, &changed);
    assert!(!comparison.matched);
    assert!(!comparison.timeline_match);
    let diff = comparison.first_divergence.as_ref().expect("diff");
    assert_eq!(diff.kind, "timeline_event");
    assert_eq!(diff.index, Some(1));
    assert_eq!(diff.field.as_deref(), Some("detail"));
    assert_eq!(diff.expected, json!("state=destroyed"));
    assert_eq!(diff.actual, json!("state=stopped"));
    assert!(diff
        .message
        .contains("first divergence at canonical event #1"));

    let mut shorter = expected.clone();
    shorter.timeline_events.pop();
    shorter.timeline_digest = Some(timeline_sha256(7, &shorter.timeline_events));
    let comparison = compare(&expected, &shorter);
    let diff = comparison.first_divergence.expect("length diff");
    assert_eq!(diff.kind, "timeline_length");
    assert_eq!(diff.index, Some(1));
    assert_eq!(diff.expected["kind"], json!("session.state"));
    assert_eq!(diff.actual, Value::Null);
    let _ = std::fs::remove_dir_all(dir_a);
    let _ = std::fs::remove_dir_all(dir_b);
}

#[test]
fn digest_mismatch_is_reported_even_when_timeline_matches() {
    let dir = temp_dir("digest");
    let expected =
        ReplayEvidence::load(&write_bundle(&dir, 7, "state=destroyed", true, true)).unwrap();
    let mut actual = expected.clone();
    actual.evidence_digest = "sha256:other".to_string();
    let comparison = compare(&expected, &actual);
    assert!(!comparison.matched);
    assert!(comparison.timeline_match);
    assert!(!comparison.digest_match);
    let diff = comparison.first_divergence.expect("digest diff");
    assert_eq!(diff.kind, "evidence_digest");
    assert_eq!(diff.field.as_deref(), Some("digest"));
    assert!(diff.message.contains("canonical timeline events match"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skip_reason_handles_partial_and_non_replayable() {
    let dir_partial = temp_dir("partial");
    let partial = ReplayEvidence::load(&write_bundle(
        &dir_partial,
        1,
        "state=destroyed",
        false,
        true,
    ))
    .unwrap();
    assert!(partial.skip_reason().unwrap().contains("complete=false"));

    let dir_kvm = temp_dir("kvm");
    let kvm =
        ReplayEvidence::load(&write_bundle(&dir_kvm, 1, "state=destroyed", true, false)).unwrap();
    assert!(kvm.skip_reason().unwrap().contains("replayable=false"));
    let _ = std::fs::remove_dir_all(dir_partial);
    let _ = std::fs::remove_dir_all(dir_kvm);
}

#[test]
fn partial_bundle_without_artifacts_still_loads_for_skip() {
    let dir = temp_dir("partial-missing-artifacts");
    let path = write_bundle(&dir, 1, "state=destroyed", false, true);
    std::fs::remove_file(dir.join("timeline.jsonl")).unwrap();
    let evidence = ReplayEvidence::load(&path).expect("partial evidence loads for skip");
    assert!(!evidence.complete);
    assert!(evidence.skip_reason().unwrap().contains("complete=false"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rejects_tampered_evidence_digest() {
    let dir = temp_dir("tampered");
    let path = write_bundle(&dir, 1, "state=destroyed", true, true);
    let mut document: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    document["manifest"]["name"] = json!("tampered");
    std::fs::write(&path, serde_json::to_string(&document).unwrap()).unwrap();
    let error = ReplayEvidence::load(&path).expect_err("tampered evidence");
    assert!(error.to_string().contains("canonical digest mismatch"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn command_args_roundtrip_is_percent_encoded_json() {
    let args = json!({"message": "a b", "list": [1, true, null], "unicode": "中文"});
    let encoded = encode_command_args(&args);
    assert!(!encoded.chars().any(char::is_whitespace), "{encoded}");
    assert_eq!(decode_command_args(&encoded).unwrap(), args);
    assert_eq!(decode_command_args("null").unwrap(), Value::Null);
    assert!(decode_command_args("%ZZ").is_err());
}

#[test]
fn rejects_tampered_artifact_bytes() {
    let dir = temp_dir("artifact");
    let path = write_bundle(&dir, 7, "state=destroyed", true, true);
    let timeline_path = dir.join("timeline.jsonl");
    let text = std::fs::read_to_string(&timeline_path).unwrap();
    std::fs::write(
        &timeline_path,
        text.replace("state=destroyed", "state=stopped"),
    )
    .unwrap();
    let error = ReplayEvidence::load(&path).expect_err("tampered timeline must fail");
    assert!(error.to_string().contains("artifact"), "{error}");
    assert!(error.to_string().contains("mismatch"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn parse_commands_accepts_multi_word_names() {
    let dir = temp_dir("multi-word");
    let mut timeline = Timeline::new(0);
    timeline.set_step(1);
    timeline.record_correlated(
        10,
        ClockDomain::Sim,
        "control.command",
        "cmd-0",
        "request_id=3 name=ip list audience=dev args=%7B%7D",
    );
    let timeline_text = timeline.to_jsonl();
    std::fs::write(dir.join("timeline.jsonl"), &timeline_text).unwrap();
    let timeline_sha = sha256_prefixed(timeline_text.as_bytes());
    let mut document = json!({
        "schema_version": 1,
        "complete": true,
        "replayable": true,
        "manifest": {
            "name": "demo",
            "digest": "sha256:manifest",
            "source": "manifest",
        },
        "replay": {
            "backend": "platform",
            "seed": 0,
            "checker_mode": "off",
            "run_time_ns": 1000,
            "quantum_ns": 100,
            "component_pins": {},
            "env": {},
        },
        "session": {
            "state": "destroyed",
            "steps": 1,
            "simulated_ns": 10,
            "command_count": 1,
            "event_count": 1,
            "exit_code": 0,
            "exit_status": "ok",
        },
        "commands": [{"request_id": 3, "name": "ip list", "args": {}, "ok": true}],
        "artifacts": [{"path": "timeline.jsonl", "bytes": timeline_text.len(), "sha256": timeline_sha}],
        "timeline": {
            "path": "timeline.jsonl",
            "digest": timeline.canonical_sha256(),
            "events": timeline.len(),
            "canonical": timeline.canonical_events().len(),
            "observed": timeline.observed_events().len(),
        },
    });
    let digest = canonical_sha256(&document);
    let object = document.as_object_mut().unwrap();
    object.insert("digest_alg".to_string(), json!("sha256"));
    object.insert("digest".to_string(), json!(digest));
    object.insert("observed".to_string(), json!({"host": "x"}));
    let path = dir.join("evidence.json");
    std::fs::write(&path, serde_json::to_string_pretty(&document).unwrap()).unwrap();
    let expected = ReplayEvidence::load(&path).expect("load evidence with multi-word command");
    assert_eq!(expected.commands.len(), 1);
    assert_eq!(expected.commands[0].name, "ip list");
    assert_eq!(expected.commands[0].request_id, 3);
    assert_eq!(expected.commands[0].audience, Audience::Dev);
    assert_eq!(expected.commands[0].args, json!({}));
    let _ = std::fs::remove_dir_all(dir);
}

fn rewrite_evidence(path: &Path, update: impl FnOnce(&mut Value)) {
    let mut document: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read evidence"))
            .expect("parse");
    update(&mut document);
    let mut body = document.clone();
    let object = body.as_object_mut().expect("object");
    object.remove("digest");
    object.remove("digest_alg");
    object.remove("observed");
    let digest = canonical_sha256(&body);
    let object = document.as_object_mut().expect("object");
    object.insert("digest_alg".to_string(), json!("sha256"));
    object.insert("digest".to_string(), json!(digest));
    object.insert("observed".to_string(), json!({"host": "x"}));
    std::fs::write(
        path,
        serde_json::to_string_pretty(&document).expect("serialize"),
    )
    .expect("write evidence");
}

#[test]
fn control_character_events_keep_canonical_timeline_digest_replayable() {
    let dir = temp_dir("control-chars");
    let detail = "state=\u{0008}\u{000c}";
    let path = write_bundle(&dir, 7, detail, true, true);
    let jsonl = std::fs::read_to_string(dir.join("timeline.jsonl")).expect("read timeline");
    assert!(jsonl.contains("\\b"), "{jsonl}");
    assert!(jsonl.contains("\\f"), "{jsonl}");
    let expected = ReplayEvidence::load(&path).expect("load control-character timeline");
    assert!(expected
        .timeline_events
        .iter()
        .any(|event| event.detail == detail));
    let comparison = compare(&expected, &expected.clone());
    assert!(
        comparison.matched,
        "control-character digest must round-trip"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rejects_timeline_paths_outside_evidence_bundle() {
    let dir = temp_dir("timeline-path");
    let path = write_bundle(&dir, 7, "state=destroyed", true, true);
    let outside = dir.join("outside.jsonl");
    std::fs::write(&outside, "{}\n").expect("write outside file");
    let outside_text = outside.to_string_lossy().into_owned();
    for bad in [
        outside_text,
        "../outside.jsonl".to_string(),
        "nested/../../outside.jsonl".to_string(),
    ] {
        rewrite_evidence(&path, |document| {
            document["timeline"]["path"] = json!(bad);
        });
        let error = ReplayEvidence::load(&path).expect_err("escape must be rejected");
        assert!(
            error.to_string().contains("escapes the bundle"),
            "{bad}: {error}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn compare_reports_override_digest_divergence() {
    let dir_a = temp_dir("overrides-a");
    let dir_b = temp_dir("overrides-b");
    let path_a = write_bundle(&dir_a, 7, "state=destroyed", true, true);
    rewrite_evidence(&path_a, |document| {
        document["replay"]["overrides_digest"] = json!("sha256:overrides");
    });
    let expected = ReplayEvidence::load(&path_a).expect("load override evidence");
    assert_eq!(
        expected.overrides_digest.as_deref(),
        Some("sha256:overrides")
    );
    let actual =
        ReplayEvidence::load(&write_bundle(&dir_b, 7, "state=destroyed", true, true)).unwrap();
    let comparison = compare(&expected, &actual);
    assert!(!comparison.matched);
    let diff = comparison.first_divergence.expect("override digest diff");
    assert_eq!(diff.kind, "replay_input");
    assert_eq!(diff.field.as_deref(), Some("overrides_digest"));
    let _ = std::fs::remove_dir_all(dir_a);
    let _ = std::fs::remove_dir_all(dir_b);
}
