//! Command admission, lifecycle, events, tick and runtime tests.

use super::*;
use crate::helpers::*;

#[test]
fn audience_is_enforced_at_submit() {
    let mut session = session_with(|registry| registry.register(DevQuery).unwrap());
    assert!(matches!(
        session.submit(Audience::User, "dev-query", Value::Null),
        Err(CommandError::AudienceDenied { .. })
    ));
    assert!(session
        .submit(Audience::Dev, "dev-query", Value::Null)
        .is_ok());
}

#[test]
fn queue_order_and_created_admission() {
    let mut session = session_with(|registry| {
        registry.register(Mutate).unwrap();
        registry.register(Query).unwrap();
    });
    let first = session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    let second = session
        .submit(Audience::User, "query", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].request_id, first);
    assert!(matches!(
        outcomes[0].result,
        Err(CommandError::AdmissionDenied { .. })
    ));
    assert_eq!(outcomes[1].request_id, second);
    assert!(outcomes[1].result.is_ok());
}

#[test]
fn mutating_is_admitted_when_running() {
    let mut session = session_with(|registry| registry.register(Mutate).unwrap());
    session.run();
    session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(outcomes[0].result.is_ok());
}

#[test]
fn mutating_is_aborted_after_shutdown() {
    let mut session = session_with(|registry| registry.register(Mutate).unwrap());
    session.run();
    session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    session.shutdown();
    let outcomes = session.drain_commands();
    assert!(matches!(
        outcomes[0].result,
        Err(CommandError::Aborted { .. })
    ));
}

#[test]
fn lifecycle_commands_transition_and_status_queries() {
    let mut session = Session::with_builtins();
    // The CLI starts a session before accepting monitor commands.
    session.run();
    assert_eq!(session.state(), SessionState::Running);

    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.drain_commands();
    assert_eq!(session.state(), SessionState::Stopped);

    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.drain_commands();
    assert_eq!(session.state(), SessionState::Running);

    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.drain_commands();
    let outcome = session
        .submit(Audience::User, "status", Value::Null)
        .map(|_| session.drain_commands())
        .unwrap();
    assert_eq!(
        outcome[0].result.as_ref().unwrap()["state"],
        json!("stopped")
    );

    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.drain_commands();
    assert_eq!(session.state(), SessionState::Destroyed);
}

#[test]
fn events_are_recorded_at_the_current_step() {
    let mut session = Session::with_builtins();
    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.advance_step();
    assert!(session.events().iter().all(|event| event.step == 1));
    let events = session.take_events();
    assert!(!events.is_empty());
    assert!(events[0].seq <= events.last().unwrap().seq);
}

#[test]
fn tick_runs_only_while_running() {
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(MockRuntime {
        steps: std::sync::Arc::clone(&steps),
        now: 0,
        started: false,
    }));
    session.run();
    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 1);

    session.submit(Audience::User, "stop", Value::Null).unwrap();
    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(session.state(), SessionState::Stopped);

    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 1);

    session.submit(Audience::User, "run", Value::Null).unwrap();
    session.tick(10).unwrap();
    assert_eq!(steps.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(session.now_ns(), Some(20));
}

#[test]
fn shutdown_drops_the_runtime() {
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(MockRuntime {
        steps,
        now: 0,
        started: false,
    }));
    session.run();
    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    assert_eq!(session.now_ns(), None);
}
