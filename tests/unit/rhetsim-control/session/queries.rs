//! Session command surface, console, logs and metrics query tests.

use super::*;
use crate::helpers::*;

#[test]
fn help_filters_commands_by_channel() {
    let mut session = session_with(|registry| {
        registry.register(HelpCommand).unwrap();
        registry.register(StatusCommand).unwrap();
        registry.register(DevQuery).unwrap();
    });
    session.submit(Audience::User, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let user = help_names(&outcomes[0]);
    assert!(user.contains(&"status".to_string()));
    assert!(user.contains(&"help".to_string()));
    assert!(!user.contains(&"dev-query".to_string()));

    session.submit(Audience::Dev, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    assert!(help_names(&outcomes[0]).contains(&"dev-query".to_string()));
}

#[test]
fn list_reports_attached_runtime() {
    let mut session = Session::with_builtins();
    session.submit(Audience::User, "list", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["attached"],
        json!(false)
    );

    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        now: 0,
        started: false,
    }));
    session.submit(Audience::User, "list", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let list = outcomes[0].result.as_ref().unwrap();
    assert_eq!(list["attached"], json!(true));
    assert_eq!(list["domains"][0]["path"], json!("/"));
    assert_eq!(list["scopes"][0]["id"], json!(0));
    assert_eq!(list["boundaries"], json!(1));
}

#[test]
fn console_requires_an_attached_console() {
    let mut session = Session::with_builtins();
    session.run().unwrap();
    session
        .submit(Audience::User, "console", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(matches!(outcomes[0].result, Err(CommandError::Handler(_))));

    session.set_console_available(true);
    session
        .submit(Audience::User, "console", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap(),
        &json!("switched to guest console (Ctrl-A c returns to monitor)")
    );
    session.stop().unwrap();
    session
        .submit(Audience::User, "console", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(matches!(
        outcomes[0].result,
        Err(CommandError::AdmissionDenied { .. })
    ));
}

#[test]
fn logs_and_evidence_need_a_run_dir() {
    let mut session = Session::with_builtins();
    for name in ["logs", "evidence", "metrics"] {
        let audience = if name == "metrics" {
            Audience::Dev
        } else {
            Audience::User
        };
        session.submit(audience, name, Value::Null).unwrap();
        let outcomes = session.drain_commands();
        assert!(matches!(outcomes[0].result, Err(CommandError::Handler(_))));
    }
}

#[test]
fn metrics_command_is_dev_only_and_caches_snapshot() {
    let temp = TempPath::new("metrics-command");
    let metrics = MetricsBundle::from_units(vec![metric_unit("npu0", 7, true)]);
    let mut session = Session::with_builtins();
    let run_dir = RunDir::new(temp.path().join("session"));
    session.set_run_dir(run_dir.clone()).unwrap();
    session.attach_runtime(Box::new(SnapshotRuntime {
        metrics: Some(metrics.clone()),
        checker: None,
        now: 0,
    }));
    session.run().unwrap();
    assert!(matches!(
        session.submit(Audience::User, "metrics", Value::Null),
        Err(CommandError::AudienceDenied {
            required: Audience::Dev
        })
    ));
    session.submit(Audience::User, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let names: Vec<String> = outcomes[0].result.as_ref().unwrap()["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    assert!(!names.contains(&"metrics".to_string()));
    session.submit(Audience::Dev, "help", Value::Null).unwrap();
    let outcomes = session.drain_commands();
    let names: Vec<String> = outcomes[0].result.as_ref().unwrap()["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&"metrics".to_string()));
    session
        .submit(Audience::Dev, "metrics", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(outcomes[0].result.as_ref().unwrap(), metrics.document());
    assert!(run_dir.metrics_path().is_file());
    session.shutdown().unwrap();
    session
        .submit(Audience::Dev, "metrics", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(outcomes[0].result.as_ref().unwrap(), metrics.document());
}
