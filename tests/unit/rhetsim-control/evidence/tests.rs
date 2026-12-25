use rhetsim_control::evidence::*;
use rhetsim_core::digest::sha256_prefixed;
use serde_json::json;
use serde_json::Value;
use std::collections::BTreeMap;

fn metadata() -> EvidenceMetadata {
    let mut metadata = EvidenceMetadata {
        manifest_digest: Some(sha256_prefixed(b"manifest")),
        overrides_digest: None,
        source: Some("scenario".to_string()),
        backend: Some("platform".to_string()),
        seed: 7,
        checker_mode: Some("off".to_string()),
        run_time_ns: Some(10_000),
        quantum_ns: Some(1_000),
        max_reboots: 0,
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
            args: Value::Null,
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
        boundaries: None,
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
    let base_metadata = metadata();
    let artifacts = [ArtifactRecord {
        path: "logs/guest.log".to_string(),
        bytes: 5,
        sha256: sha256_prefixed(b"hello"),
        observed: None,
    }];
    let text = evidence_json(&input(&base_metadata), &artifacts).expect("evidence JSON");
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

    let mut later = input(&base_metadata);
    later.ended_at_unix_ns = 999;
    let later_text = evidence_json(&later, &artifacts).expect("later evidence");
    let later_value: Value = serde_json::from_str(&later_text).expect("parse later");
    assert_eq!(later_value["digest"], value["digest"]);

    // overrides_digest is additive: omitted when no overrides were applied so
    // existing evidence digests remain stable, and recorded when present.
    assert!(value["replay"].get("overrides_digest").is_none());
    let mut with_overrides = metadata();
    with_overrides.overrides_digest = Some(sha256_prefixed(b"overrides"));
    let override_text =
        evidence_json(&input(&with_overrides), &artifacts).expect("override evidence");
    let override_value: Value = serde_json::from_str(&override_text).expect("parse overrides");
    assert_eq!(
        override_value["replay"]["overrides_digest"],
        json!(sha256_prefixed(b"overrides"))
    );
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

#[test]
fn canonical_json_matches_serde_json_escaping_for_control_characters() {
    let control: String = (0u8..=0x1f).map(char::from).collect();
    let text = format!("{control}\"\\/中文");
    let value = json!({"text": text});
    assert_eq!(
        canonical_json(&value),
        serde_json::to_string(&json!({"text": text})).expect("serde_json string")
    );
    assert_eq!(
        canonical_json(&json!({"text": "\u{0008}\u{000c}"})),
        r#"{"text":"\b\f"}"#
    );
}
