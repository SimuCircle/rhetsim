//! CLI-UX P2.B — user-facing inspect/validate/evidence subcommands and
//! structured `--error-json` errors.

#[path = "../support/mod.rs"]
mod support;
use rhetsim_core::digest::sha256_prefixed;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run_cli(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim-cli")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-cli-subcommands-{label}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write fixture");
    path
}

const MANIFEST: &str = r#"name = "sub-demo"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#;

const INVALID_MANIFEST: &str = r#"name = "bad-demo"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#;

#[test]
fn inspect_default_overview_and_json() {
    let dir = temp_dir("inspect");
    let manifest = write_file(&dir, "manifest.toml", MANIFEST);
    let path = manifest.to_str().unwrap();

    let text = run_cli(&["inspect", path]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(text.stderr.is_empty(), "{}", stderr(&text));
    let body = stdout(&text);
    for needle in [
        "Manifest 'sub-demo' (1 domain(s), 0 boundary(ies), 0 power grant(s), 0 boot step(s))",
        "Domains (1) for 'sub-demo':",
        "root  parent=-",
        "Execution scopes (1) for 'sub-demo':",
        "  [0] mode=deterministic origin=domain:root state=created domains=root units=1 buses=0",
        "Boundaries (0) for 'sub-demo':",
        "Power domains (1) for 'sub-demo':",
        "Boot asset plan for 'sub-demo':",
        "Boot sequence (0 step(s)):",
    ] {
        assert!(body.contains(needle), "inspect missing {needle:?}:\n{body}");
    }

    let json_output = run_cli(&["inspect", path, "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("inspect JSON");
    assert_eq!(payload["name"], "sub-demo");
    assert_eq!(payload["domain_count"], 1);
    assert_eq!(payload["scope_count"], 1);
    assert_eq!(payload["boundary_count"], 0);
    assert_eq!(payload["domains"][0]["path"], "root");
    assert_eq!(payload["domains"][0]["units"], 1);
    assert_eq!(payload["domains"][0]["execution"], "inherit");
    assert_eq!(payload["boot_plan"][0]["domain"], "root");
    assert_eq!(payload["boot_plan"][0]["role"], "root");
    assert_eq!(payload["warnings"]["boot"], serde_json::json!([]));

    let legacy = run_cli(&[path, "--list-domains"]);
    let subcommand = run_cli(&["inspect", path, "--list-domains"]);
    assert_eq!(subcommand.status.code(), Some(0), "{}", stderr(&subcommand));
    assert_eq!(stdout(&subcommand), stdout(&legacy));

    let json_action = run_cli(&["inspect", path, "--list-domains", "--json"]);
    assert_eq!(
        json_action.status.code(),
        Some(2),
        "{}",
        stderr(&json_action)
    );
    assert!(
        stderr(&json_action).contains("--json"),
        "{}",
        stderr(&json_action)
    );

    let missing = run_cli(&["inspect"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr(&missing).contains("missing inspect source"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn validate_accepts_valid_and_rejects_invalid_sources() {
    let dir = temp_dir("validate");
    let manifest = write_file(&dir, "manifest.toml", MANIFEST);
    let path = manifest.to_str().unwrap();

    let text = run_cli(&["validate", path]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(text.stderr.is_empty(), "{}", stderr(&text));
    assert!(
        stdout(&text).starts_with("valid: sub-demo (1 domain(s), 0 boundary(ies), 0 warning(s))"),
        "{}",
        stdout(&text)
    );

    let json_output = run_cli(&["validate", path, "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("validate JSON");
    assert_eq!(payload["valid"], true);
    assert_eq!(payload["name"], "sub-demo");
    assert_eq!(payload["domains"], 1);
    assert_eq!(payload["boundaries"], 0);
    assert_eq!(payload["warnings"], serde_json::json!([]));

    let bad = write_file(&dir, "bad.toml", INVALID_MANIFEST);
    let invalid = run_cli(&["validate", bad.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(1), "{}", stderr(&invalid));
    assert!(invalid.stdout.is_empty());
    let error = stderr(&invalid);
    assert!(error.starts_with("rhetsim-cli: error:"), "{error}");
    assert!(error.contains("duplicate unit id"), "{error}");

    let invalid_json = run_cli(&["--error-json", "validate", bad.to_str().unwrap()]);
    assert_eq!(invalid_json.status.code(), Some(1));
    assert!(invalid_json.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&invalid_json)).expect("error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim-cli");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert_eq!(payload["error"]["exit_code"], 1);
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("duplicate unit id")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn scenario_sources_work_for_inspect_and_validate() {
    let dir = temp_dir("scenario");
    let scenario_text = format!(
        r#"{MANIFEST}
[scenario]
schema_version = 1
description = "subcommand scenario"

[scenario.run]
run_time_ns = 1000
quantum_ns = 100
"#
    );
    let scenario = write_file(&dir, "demo.toml", &scenario_text);
    let path = scenario.to_str().unwrap();

    let inspect = run_cli(&["inspect", path, "--json"]);
    assert_eq!(inspect.status.code(), Some(0), "{}", stderr(&inspect));
    let payload: Value = serde_json::from_str(&stdout(&inspect)).expect("inspect scenario JSON");
    assert_eq!(payload["name"], "sub-demo");
    assert_eq!(payload["domain_count"], 1);

    let validate = run_cli(&["validate", path, "--json"]);
    assert_eq!(validate.status.code(), Some(0), "{}", stderr(&validate));
    let payload: Value = serde_json::from_str(&stdout(&validate)).expect("validate scenario JSON");
    assert_eq!(payload["valid"], true);
    assert_eq!(payload["name"], "sub-demo");

    let bad_meta = write_file(
        &dir,
        "bad-meta.toml",
        &format!("{MANIFEST}\n[scenario]\nschema_version = 2\n"),
    );
    let invalid = run_cli(&["--error-json", "validate", bad_meta.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&invalid)).expect("scenario error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("unsupported scenario schema_version 2")));
    let _ = std::fs::remove_dir_all(dir);
}

fn write_evidence_bundle(run_dir: &Path) {
    std::fs::create_dir_all(run_dir).expect("create run dir");
    let report = "# Evidence report\n";
    std::fs::write(run_dir.join("report.md"), report).expect("write report");
    let timeline_text = rhetsim_core::time::Timeline::new(0).to_jsonl();
    std::fs::write(run_dir.join("timeline.jsonl"), &timeline_text).expect("write timeline");
    let timeline_digest = rhetsim_control::replay::timeline_sha256(0, &[]);
    let mut document = serde_json::json!({
        "schema_version": 1,
        "complete": true,
        "replayable": true,
        "manifest": {"name": "sub-evidence", "digest": null, "source": "scenario"},
        "replay": {
            "backend": "platform",
            "seed": 0,
            "checker_mode": "warn",
            "run_time_ns": 100,
            "quantum_ns": 10,
            "component_pins": {},
            "env": {},
        },
        "session": {
            "state": "destroyed",
            "steps": 1,
            "simulated_ns": 10,
            "command_count": 0,
            "event_count": 0,
            "exit_code": 0,
            "exit_status": "ok",
        },
        "commands": [],
        "checker": {
            "path": "checker.json",
            "mode": "warn",
            "status": "passed",
            "passed": true,
            "violations": 0,
            "summary": {"total": 0, "by_rule": []},
        },
        "metrics": {
            "path": "metrics.json",
            "digest": "sha256:00",
            "units": 0,
            "descriptors": 0,
            "canonical_samples": 0,
            "observed_samples": 0,
        },
        "timeline": {
            "path": "timeline.jsonl",
            "digest": timeline_digest,
            "events": 0,
            "canonical": 0,
            "observed": 0,
        },
        "artifacts": [
            {
                "path": "report.md",
                "bytes": report.len(),
                "sha256": sha256_prefixed(report.as_bytes()),
            },
            {
                "path": "timeline.jsonl",
                "bytes": timeline_text.len(),
                "sha256": sha256_prefixed(timeline_text.as_bytes()),
            },
        ],
    });
    let digest = rhetsim_control::canonical_sha256(&document);
    let object = document.as_object_mut().expect("evidence object");
    object.insert("digest_alg".to_string(), serde_json::json!("sha256"));
    object.insert("digest".to_string(), serde_json::json!(digest));
    object.insert("observed".to_string(), serde_json::json!({}));
    std::fs::write(
        run_dir.join("evidence.json"),
        serde_json::to_string_pretty(&document).expect("serialize evidence"),
    )
    .expect("write evidence");
}

#[test]
fn evidence_show_reports_summary_and_verifies_artifacts() {
    let dir = temp_dir("evidence");
    let run_dir = dir.join("run");
    write_evidence_bundle(&run_dir);
    let path = run_dir.to_str().unwrap();

    let text = run_cli(&["evidence", "show", path]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(text.stderr.is_empty(), "{}", stderr(&text));
    let body = stdout(&text);
    for needle in [
        "Evidence: ",
        "status: complete (complete=true, replayable=true)",
        "digest: sha256:",
        "manifest: sub-evidence (source=scenario",
        "replay: backend=platform seed=0 checker_mode=warn",
        "session: state=destroyed exit=ok steps=1",
        "checker: mode=warn status=passed violations=0",
        "metrics: units=0 descriptors=0 canonical_samples=0 observed_samples=0",
        "timeline: events=0 canonical=0 observed=0",
        "artifacts: 2 verified",
    ] {
        assert!(
            body.contains(needle),
            "evidence show missing {needle:?}:\n{body}"
        );
    }

    let json_output = run_cli(&["evidence", "show", path, "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("evidence JSON");
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["complete"], true);
    assert_eq!(payload["replayable"], true);
    assert_eq!(payload["digest_verified"], true);
    assert_eq!(payload["manifest"]["name"], "sub-evidence");
    assert_eq!(payload["artifact_count"], 2);
    assert_eq!(payload["artifacts_verified"], true);
    assert_eq!(payload["session"]["state"], "destroyed");

    let report = run_dir.join("report.md");
    let original = std::fs::read(&report).expect("read report");
    std::fs::write(&report, b"# Tampered report\n").expect("tamper report");
    let tampered_artifact = run_cli(&["--error-json", "evidence", "show", path]);
    assert_eq!(tampered_artifact.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&tampered_artifact)).expect("error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("report.md") && message.contains("sha256")));
    std::fs::write(&report, original).expect("restore report");

    let evidence_path = run_dir.join("evidence.json");
    let original_evidence = std::fs::read_to_string(&evidence_path).expect("read evidence");
    let mutated = original_evidence.replace("sub-evidence", "sub-evidence-tampered");
    std::fs::write(&evidence_path, mutated).expect("tamper evidence");
    let tampered_digest = run_cli(&["evidence", "show", path]);
    assert_eq!(tampered_digest.status.code(), Some(1));
    assert!(stderr(&tampered_digest).contains("canonical digest mismatch"));
    std::fs::write(&evidence_path, original_evidence).expect("restore evidence");

    let missing = run_cli(&["evidence", "show", dir.join("missing").to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("evidence file not found"));

    let bad_command = run_cli(&["evidence", "list", path]);
    assert_eq!(bad_command.status.code(), Some(2));
    assert!(stderr(&bad_command).contains("expected show"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn error_json_covers_usage_runtime_and_both_binaries() {
    let dir = temp_dir("error-json");

    let usage = run_cli(&["--error-json", "--bogus"]);
    assert_eq!(usage.status.code(), Some(2));
    assert!(usage.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&usage)).expect("usage error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim-cli");
    assert_eq!(payload["error"]["kind"], "usage");
    assert_eq!(payload["error"]["exit_code"], 2);
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("--bogus")));

    let missing = run_cli(&["--error-json"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(missing.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&missing)).expect("missing path JSON");
    assert_eq!(payload["error"]["kind"], "usage");
    assert_eq!(payload["error"]["message"], "missing manifest path");

    let runtime = run_cli(&["--error-json", dir.join("missing.toml").to_str().unwrap()]);
    assert_eq!(runtime.status.code(), Some(1));
    assert!(runtime.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&runtime)).expect("runtime error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim-cli");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert_eq!(payload["error"]["exit_code"], 1);

    let test_usage = Command::new(support::test_bin())
        .args(["--error-json", "--bogus"])
        .output()
        .expect("run rhetsim-test");
    assert_eq!(test_usage.status.code(), Some(2));
    let payload: Value = serde_json::from_str(&stderr(&test_usage)).expect("test error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim-test");
    assert_eq!(payload["error"]["kind"], "usage");

    let success = run_cli(&["--error-json", "--version"]);
    assert_eq!(success.status.code(), Some(0));
    assert!(success.stderr.is_empty());
    assert!(stdout(&success).starts_with("rhetsim-cli "));

    let manifest = write_file(&dir, "manifest.toml", MANIFEST);
    let valid = run_cli(&["--error-json", "validate", manifest.to_str().unwrap()]);
    assert_eq!(valid.status.code(), Some(0));
    assert!(valid.stderr.is_empty());
    assert!(stdout(&valid).starts_with("valid: sub-demo"));
    let _ = std::fs::remove_dir_all(dir);
}
