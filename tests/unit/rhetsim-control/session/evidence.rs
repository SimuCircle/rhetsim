//! Evidence bundle, checker gate and metric digest tests.

use super::*;
use crate::helpers::*;

#[test]
fn shutdown_writes_minimal_evidence() {
    let temp = TempPath::new("evidence");
    let mut session = Session::with_builtins();
    session.set_label("demo manifest");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    std::fs::write(run_dir.logs_dir().join("guest.log"), b"hello").unwrap();

    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.run().unwrap();
    session.tick(10).unwrap();

    session
        .submit(Audience::User, "status", Value::Null)
        .unwrap();
    let outcomes = session.tick(10).unwrap();
    let status = outcomes[0].result.as_ref().unwrap();
    assert_eq!(status["now_ns"], json!(10));
    assert_eq!(
        status["run_dir"],
        json!(run_dir.root().display().to_string())
    );

    session.submit(Audience::User, "logs", Value::Null).unwrap();
    let outcomes = session.tick(10).unwrap();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["logs"][0],
        json!("guest.log")
    );

    session
        .submit(Audience::User, "evidence", Value::Null)
        .unwrap();
    let outcomes = session.tick(10).unwrap();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["complete"],
        json!(false)
    );

    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);

    let evidence_path = run_dir.evidence_path();
    let text = std::fs::read_to_string(&evidence_path).unwrap();
    let evidence: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(evidence["schema_version"], json!(1));
    assert_eq!(evidence["manifest"]["name"], json!("demo manifest"));
    assert_eq!(evidence["session"]["state"], json!("destroyed"));
    assert_eq!(evidence["session"]["steps"], json!(5));
    assert_eq!(evidence["session"]["simulated_ns"], json!(40));
    assert_eq!(evidence["session"]["command_count"], json!(4));
    assert_eq!(evidence["session"]["exit_status"], json!("ok"));
    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["replayable"], json!(true));
    assert_eq!(evidence["digest_alg"], json!("sha256"));
    assert_eq!(
        evidence["manifest"]["digest"],
        json!(rhetsim_core::digest::sha256_prefixed(b"manifest"))
    );
    assert_eq!(evidence["replay"]["seed"], json!(9));
    let digest = evidence["digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"), "{digest}");
    let mut body = evidence.clone();
    let object = body.as_object_mut().unwrap();
    object.remove("digest");
    object.remove("digest_alg");
    object.remove("observed");
    assert_eq!(digest, rhetsim_control::evidence::canonical_sha256(&body));
    let artifacts = evidence["artifacts"].as_array().unwrap();
    assert!(
        !artifacts
            .iter()
            .any(|artifact| artifact["path"] == "logs/guest.log"),
        "host logs are observed, not canonical artifacts"
    );
    let guest = evidence["observed"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == "logs/guest.log")
        .expect("observed guest log artifact");
    assert_eq!(guest["bytes"], json!(5));
    assert_eq!(
        guest["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(b"hello"))
    );
    assert!(artifacts
        .iter()
        .any(|artifact| artifact["path"] == "report.md"));
    assert!(run_dir.report_path().is_file());
    assert!(!run_dir.root().join("evidence.json.tmp").exists());
    assert!(!run_dir.root().join("report.md.tmp").exists());

    session.finalize_evidence().unwrap();
    assert_eq!(std::fs::read_to_string(&evidence_path).unwrap(), text);

    session
        .submit(Audience::User, "evidence", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["complete"],
        json!(true)
    );
}

#[test]
fn partial_evidence_is_written_on_abort_and_stop_does_not_finalize() {
    let temp = TempPath::new("partial-evidence");
    let mut session = Session::with_builtins();
    session.set_label("aborted manifest");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.run().unwrap();
    session.tick(10).unwrap();
    session.stop().unwrap();
    assert!(!run_dir.evidence_path().exists(), "stop must not finalize");

    session.set_exit_code(1);
    let path = session
        .finalize_partial_evidence()
        .unwrap()
        .expect("partial evidence path");
    assert_eq!(path, run_dir.evidence_path());
    let evidence: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(evidence["complete"], json!(false));
    assert_eq!(evidence["session"]["state"], json!("stopped"));
    assert_eq!(evidence["session"]["exit_code"], json!(1));
    assert_eq!(evidence["session"]["exit_status"], json!("partial"));
    assert_eq!(evidence["replayable"], json!(true));

    session
        .submit(Audience::User, "evidence", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["complete"],
        json!(false)
    );

    session.shutdown().unwrap();
    session.set_exit_code(0);
    session.finalize_evidence().unwrap();
    let evidence: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["session"]["state"], json!("destroyed"));
    assert_eq!(evidence["session"]["exit_status"], json!("ok"));
}

#[test]
fn evidence_bundle_writes_metrics_and_checker_artifacts() {
    let temp = TempPath::new("metrics-checker");
    let metrics = MetricsBundle::from_units(vec![metric_unit("npu0", 4, true)]);
    let checker = CheckerBundle::from_violations(
        rhetsim_core::checker::CheckerMode::Warn,
        vec![violation("misaligned")],
    );
    let (run_dir, evidence, _session) = finalized_evidence(
        &temp,
        SnapshotRuntime {
            metrics: Some(metrics.clone()),
            checker: Some(checker),
            now: 0,
        },
        Some("warn"),
    );

    let metrics_text = std::fs::read_to_string(run_dir.metrics_path()).unwrap();
    let metrics_value: Value = serde_json::from_str(&metrics_text).unwrap();
    assert_eq!(metrics_value["units"][0]["id"], json!("npu0"));
    assert_eq!(metrics_value["units"][0]["samples"][0]["value"], json!(4));
    assert_eq!(metrics_value["digest"], json!(metrics.canonical_digest()));
    let checker_value: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.checker_path()).unwrap()).unwrap();
    assert_eq!(checker_value["mode"], json!("warn"));
    assert_eq!(checker_value["status"], json!("passed"));
    assert_eq!(checker_value["summary"]["total"], json!(1));

    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["session"]["exit_status"], json!("ok"));
    assert_eq!(evidence["metrics"]["path"], json!("metrics.json"));
    assert_eq!(
        evidence["metrics"]["digest"],
        json!(metrics.canonical_digest())
    );
    assert_eq!(evidence["metrics"]["units"], json!(1));
    assert_eq!(evidence["metrics"]["canonical_samples"], json!(1));
    assert_eq!(evidence["checker"]["mode"], json!("warn"));
    assert_eq!(evidence["checker"]["status"], json!("passed"));
    assert_eq!(evidence["checker"]["violations"], json!(1));

    let artifacts = evidence["artifacts"].as_array().unwrap();
    for (path, file) in [
        ("metrics.json", run_dir.metrics_path()),
        ("checker.json", run_dir.checker_path()),
        ("report.md", run_dir.report_path()),
    ] {
        let artifact = artifacts
            .iter()
            .find(|artifact| artifact["path"] == path)
            .unwrap_or_else(|| panic!("missing artifact {path}"));
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(artifact["bytes"], json!(bytes.len() as u64));
        assert_eq!(
            artifact["sha256"],
            json!(rhetsim_core::digest::sha256_prefixed(&bytes))
        );
    }
    let report = std::fs::read_to_string(run_dir.report_path()).unwrap();
    assert!(report.contains("metrics: 1 unit(s)"), "{report}");
    assert!(
        report.contains("checker: mode warn status **passed** violations 1"),
        "{report}"
    );
    assert!(report.contains("`metrics.json`"), "{report}");
    assert!(report.contains("`checker.json`"), "{report}");
    let digest = evidence["digest"].as_str().unwrap();
    let mut body = evidence.clone();
    let object = body.as_object_mut().unwrap();
    object.remove("digest");
    object.remove("digest_alg");
    object.remove("observed");
    assert_eq!(digest, rhetsim_control::evidence::canonical_sha256(&body));
}

#[test]
fn fail_checker_violation_fails_the_evidence_gate() {
    let temp = TempPath::new("checker-fail");
    let checker = CheckerBundle::from_violations(
        rhetsim_core::checker::CheckerMode::Fail,
        vec![violation("unmapped")],
    );
    let (run_dir, evidence, session) = finalized_evidence(
        &temp,
        SnapshotRuntime {
            metrics: Some(MetricsBundle::empty()),
            checker: Some(checker),
            now: 0,
        },
        Some("fail"),
    );
    assert!(session.checker_failed());
    assert!(session
        .checker_failure_message()
        .unwrap()
        .contains("checker failed"));
    assert_eq!(evidence["complete"], json!(true));
    assert_eq!(evidence["session"]["exit_code"], json!(1));
    assert_eq!(evidence["session"]["exit_status"], json!("failed"));
    assert_eq!(evidence["checker"]["mode"], json!("fail"));
    assert_eq!(evidence["checker"]["status"], json!("failed"));
    assert_eq!(evidence["checker"]["passed"], json!(false));
    let checker_value: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.checker_path()).unwrap()).unwrap();
    assert_eq!(checker_value["status"], json!("failed"));
    assert_eq!(checker_value["violations"][0]["rule"], json!("unmapped"));
}

#[test]
fn observed_metric_values_do_not_change_evidence_digest() {
    let temp_a = TempPath::new("observed-a");
    let temp_b = TempPath::new("observed-b");
    let bundle_a = MetricsBundle::from_units(vec![
        metric_unit("npu0", 2, true),
        metric_unit("host0", 10, false),
    ]);
    let bundle_b = MetricsBundle::from_units(vec![
        metric_unit("npu0", 2, true),
        metric_unit("host0", 999, false),
    ]);
    let (run_dir_a, evidence_a, _) = finalized_evidence(
        &temp_a,
        SnapshotRuntime {
            metrics: Some(bundle_a.clone()),
            checker: Some(CheckerBundle::off()),
            now: 0,
        },
        Some("off"),
    );
    let (_run_dir_b, evidence_b, _) = finalized_evidence(
        &temp_b,
        SnapshotRuntime {
            metrics: Some(bundle_b),
            checker: Some(CheckerBundle::off()),
            now: 0,
        },
        Some("off"),
    );
    assert_eq!(evidence_a["digest"], evidence_b["digest"]);
    let metrics_artifact = evidence_a["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == "metrics.json")
        .unwrap();
    assert_eq!(
        metrics_artifact["sha256"],
        json!(bundle_a.canonical_digest())
    );
    let raw = std::fs::read(run_dir_a.metrics_path()).unwrap();
    let observed_artifact = evidence_a["observed"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == "metrics.json")
        .unwrap();
    assert_eq!(observed_artifact["bytes"], json!(raw.len() as u64));
    assert_eq!(
        observed_artifact["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(&raw))
    );
}

#[test]
fn canonical_artifacts_exclude_logs_and_unknown_run_dir_files() {
    let run = |temp: &TempPath, log: &[u8], extra: &[u8]| {
        let mut session = Session::with_builtins();
        session.set_label("boundary manifest");
        session.set_evidence_metadata(test_metadata());
        let run_dir = RunDir::new(temp.path().join("session"));
        session.set_run_dir(run_dir.clone()).unwrap();
        session.attach_runtime(Box::new(SnapshotRuntime {
            metrics: Some(MetricsBundle::empty()),
            checker: Some(CheckerBundle::off()),
            now: 0,
        }));
        session.run().unwrap();
        session.tick(10).unwrap();
        std::fs::write(run_dir.logs_dir().join("guest.log"), log).unwrap();
        std::fs::write(run_dir.root().join("unrelated.txt"), extra).unwrap();
        session.shutdown().unwrap();
        session.finalize_evidence().unwrap();
        let evidence: Value =
            serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap())
                .unwrap();
        (run_dir, evidence)
    };
    let temp_a = TempPath::new("boundary-a");
    let temp_b = TempPath::new("boundary-b");
    let (run_dir_a, evidence_a) = run(&temp_a, b"log-a", b"extra-a");
    let (_run_dir_b, evidence_b) = run(&temp_b, b"log-b", b"extra-b");
    assert_eq!(evidence_a["digest"], evidence_b["digest"]);
    let artifacts = evidence_a["artifacts"].as_array().unwrap();
    let paths: Vec<&str> = artifacts
        .iter()
        .filter_map(|artifact| artifact["path"].as_str())
        .collect();
    assert!(paths.contains(&"timeline.jsonl"), "{paths:?}");
    assert!(paths.contains(&"metrics.json"), "{paths:?}");
    assert!(paths.contains(&"checker.json"), "{paths:?}");
    assert!(paths.contains(&"report.md"), "{paths:?}");
    assert!(!paths.contains(&"logs/guest.log"), "{paths:?}");
    assert!(!paths.contains(&"unrelated.txt"), "{paths:?}");
    let observed = evidence_a["observed"]["artifacts"].as_array().unwrap();
    assert!(observed
        .iter()
        .any(|artifact| artifact["path"] == "logs/guest.log"));
    assert!(!observed
        .iter()
        .any(|artifact| artifact["path"] == "unrelated.txt"));
    assert!(run_dir_a.logs_dir().join("guest.log").is_file());
}

#[test]
fn replay_load_rejects_deleted_observed_artifact() {
    let temp = TempPath::new("observed-delete");
    let mut session = Session::with_builtins();
    session.set_label("observed delete");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    std::fs::write(run_dir.logs_dir().join("guest.log"), b"hello").unwrap();
    session.attach_runtime(Box::new(SnapshotRuntime {
        metrics: Some(MetricsBundle::empty()),
        checker: Some(CheckerBundle::off()),
        now: 0,
    }));
    session.run().unwrap();
    session.tick(10).unwrap();
    session.shutdown().unwrap();
    session.finalize_evidence().unwrap();

    std::fs::remove_file(run_dir.logs_dir().join("guest.log")).unwrap();
    let error = rhetsim_control::ReplayEvidence::load(&run_dir.evidence_path())
        .expect_err("deleted observed log must fail verification");
    let message = error.to_string();
    assert!(message.contains("observed artifact"), "{message}");
    assert!(message.contains("guest.log"), "{message}");
}

#[test]
fn auto_finalize_failure_sets_exit_code_and_error_event() {
    let temp = TempPath::new("auto-finalize-failure");
    let mut session = Session::with_builtins();
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    std::fs::create_dir_all(run_dir.evidence_path()).unwrap();
    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.run().unwrap();
    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    assert_eq!(session.exit_code(), 1);
    assert!(session.events().iter().any(|event| {
        event.kind == "session.error"
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("evidence finalize failed"))
    }));
    let error = session.take_evidence_error().expect("evidence error");
    assert!(error.to_string().contains("write evidence"), "{error}");
}
