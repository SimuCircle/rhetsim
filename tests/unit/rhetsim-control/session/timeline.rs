//! Timeline bundle and command tests.

use super::*;
use crate::helpers::*;

#[test]
fn timeline_bundle_records_lifecycle_and_control_correlation() {
    let temp = TempPath::new("timeline-bundle");
    let mut session = Session::with_builtins();
    session.set_label("timeline manifest");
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
    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.tick(10).unwrap();
    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.tick(10).unwrap();
    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    assert!(session.evidence_complete());

    let (header, events) = read_timeline(&run_dir);
    assert_eq!(header["schema_version"], json!(1));
    assert_eq!(header["seed"], json!(9));
    let digest = header["canonical_digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"));
    let mut previous = (0u64, 0u64);
    for event in &events {
        let step = event["step"].as_u64().unwrap();
        let seq = event["seq"].as_u64().unwrap();
        assert!((step, seq) >= previous, "timeline not sorted: {events:?}");
        previous = (step, seq);
        assert!(event.get("domain").is_some());
        assert!(event.get("kind").is_some());
        assert!(event.get("correlation_id").is_some());
        assert!(event.get("parent_id").is_some());
    }

    let command = events
        .iter()
        .find(|event| {
            event["kind"] == json!("control.command")
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("name=stop"))
        })
        .expect("stop control.command event");
    assert_eq!(command["correlation_id"], json!("cmd-0"));
    let command_id = command["id"].as_u64().unwrap();
    let state = events
        .iter()
        .find(|event| {
            event["kind"] == json!("session.state")
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("state=stopped"))
        })
        .expect("stopped session.state event");
    assert_eq!(state["correlation_id"], json!("cmd-0"));
    assert_eq!(state["parent_id"], json!(command_id));
    let completed = events
        .iter()
        .find(|event| {
            event["kind"] == json!("control.completed") && event["correlation_id"] == json!("cmd-0")
        })
        .expect("stop control.completed event");
    assert_eq!(completed["parent_id"], json!(command_id));
    assert!(events.iter().any(|event| {
        event["kind"] == json!("checker.result") && event["correlation_id"] == json!("checker")
    }));
    assert!(events.iter().any(|event| {
        event["kind"] == json!("metrics.snapshot") && event["correlation_id"] == json!("metrics")
    }));

    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap()).unwrap();
    assert_eq!(evidence["timeline"]["path"], json!("timeline.jsonl"));
    assert_eq!(evidence["timeline"]["digest"], json!(digest));
    assert_eq!(evidence["timeline"]["events"], json!(events.len()));
    assert_eq!(evidence["timeline"]["canonical"], json!(events.len()));
    assert_eq!(evidence["timeline"]["observed"], json!(0));
    let timeline_file = std::fs::read(run_dir.timeline_path()).unwrap();
    let artifact = evidence["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == json!("timeline.jsonl"))
        .expect("timeline artifact");
    assert_eq!(artifact["bytes"], json!(timeline_file.len() as u64));
    assert_eq!(
        artifact["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(&timeline_file))
    );
    let report = std::fs::read_to_string(run_dir.report_path()).unwrap();
    assert!(
        report.contains(&format!("timeline: {} event(s)", events.len())),
        "{report}"
    );
}

#[test]
fn observed_timeline_events_are_excluded_from_evidence_digest() {
    let run = |temp: &TempPath, detail: &str| {
        let mut session = Session::with_builtins();
        session.set_label("timeline observed");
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
        {
            let handle = session.timeline_handle();
            let mut timeline = handle.lock().unwrap();
            let time_ns = timeline.last_time_ns().saturating_add(1);
            timeline.record_observed(
                time_ns,
                rhetsim_core::time::ClockDomain::Host,
                "host.sample",
                detail,
            );
        }
        session.shutdown().unwrap();
        session.finalize_evidence().unwrap();
        let evidence: Value =
            serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap())
                .unwrap();
        (run_dir, evidence)
    };
    let temp_a = TempPath::new("timeline-observed-a");
    let temp_b = TempPath::new("timeline-observed-b");
    let (run_dir_a, evidence_a) = run(&temp_a, "host=1");
    let (_run_dir_b, evidence_b) = run(&temp_b, "host=2");
    assert_eq!(evidence_a["digest"], evidence_b["digest"]);
    assert_eq!(
        evidence_a["timeline"]["digest"],
        evidence_b["timeline"]["digest"]
    );
    assert_eq!(evidence_a["timeline"]["observed"], json!(1));
    let raw_a = std::fs::read(run_dir_a.timeline_path()).unwrap();
    let raw_b = std::fs::read(temp_b.path().join("session/timeline.jsonl")).unwrap();
    assert_ne!(raw_a, raw_b);
    let artifact = evidence_a["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == json!("timeline.jsonl"))
        .unwrap();
    assert_eq!(artifact["sha256"], evidence_a["timeline"]["digest"]);
    let observed_artifact = evidence_a["observed"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["path"] == json!("timeline.jsonl"))
        .unwrap();
    assert_eq!(observed_artifact["bytes"], json!(raw_a.len() as u64));
    assert_eq!(
        observed_artifact["sha256"],
        json!(rhetsim_core::digest::sha256_prefixed(&raw_a))
    );
    let timeline_text = String::from_utf8(raw_a).unwrap();
    assert!(timeline_text.contains("\"observed\":true"));
    assert!(timeline_text.contains("\"domain\":\"host\""));
}

#[test]
fn timeline_command_is_dev_only_and_reports_events() {
    let mut session = Session::with_builtins();
    let handle = rhetsim_core::time::Timeline::handle(5);
    {
        let mut timeline = handle.lock().unwrap();
        timeline.set_step(2);
        timeline.record_correlated(
            10,
            rhetsim_core::time::ClockDomain::Sim,
            "control.command",
            "cmd-7",
            "name=status",
        );
        timeline.record_observed(
            15,
            rhetsim_core::time::ClockDomain::Host,
            "host.sample",
            "host=1",
        );
    }
    session.attach_timeline(handle.clone());
    session.run().unwrap();
    assert!(matches!(
        session.submit(Audience::User, "timeline", Value::Null),
        Err(CommandError::AudienceDenied {
            required: Audience::Dev
        })
    ));
    session
        .submit(Audience::Dev, "timeline", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    let result = outcomes[0].result.as_ref().unwrap();
    assert_eq!(result["schema_version"], json!(1));
    assert_eq!(result["seed"], json!(5));
    assert_eq!(result["digest_alg"], json!("sha256"));
    assert!(result["digest"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(result["summary"]["observed"], json!(1));
    let events = result["events"].as_array().unwrap();
    assert_eq!(result["summary"]["events"], json!(events.len()));
    assert_eq!(
        result["summary"]["canonical"],
        json!(events
            .iter()
            .filter(|event| event["observed"] == json!(false))
            .count())
    );
    assert!(events.len() >= 3);
    assert!(events.iter().any(|event| {
        event["kind"] == json!("control.command")
            && event["correlation_id"] == json!("cmd-7")
            && event["step"] == json!(2)
    }));
    assert!(events
        .iter()
        .any(|event| { event["observed"] == json!(true) && event["domain"] == json!("host") }));
}

#[test]
fn command_args_are_recorded_in_timeline_and_evidence() {
    let temp = TempPath::new("timeline-args");
    let mut session = session_with(|registry| registry.register(EchoArgs).unwrap());
    session.set_label("args manifest");
    session.set_evidence_metadata(test_metadata());
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(SnapshotRuntime {
        metrics: Some(MetricsBundle::empty()),
        checker: Some(CheckerBundle::off()),
        now: 0,
    }));
    session.run().unwrap();
    let args = json!({"message": "hello world", "items": [1, 2]});
    session
        .submit(Audience::User, "echo", args.clone())
        .unwrap();
    session.tick(10).unwrap();
    session.shutdown().unwrap();
    session.finalize_evidence().unwrap();

    let (_header, events) = read_timeline(&run_dir);
    let command = events
        .iter()
        .find(|event| {
            event["kind"] == json!("control.command")
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("name=echo"))
        })
        .expect("echo control.command event");
    let detail = command["detail"].as_str().unwrap();
    let encoded = detail
        .split_whitespace()
        .find_map(|token| token.strip_prefix("args="))
        .expect("args token");
    assert_eq!(
        rhetsim_control::replay::decode_command_args(encoded).unwrap(),
        args
    );

    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(run_dir.evidence_path()).unwrap()).unwrap();
    assert_eq!(evidence["commands"][0]["name"], json!("echo"));
    assert_eq!(evidence["commands"][0]["args"], args);
    let loaded =
        rhetsim_control::ReplayEvidence::load(&run_dir.evidence_path()).expect("load evidence");
    assert_eq!(loaded.commands[0].name, "echo");
    assert_eq!(loaded.commands[0].args, args);
}
