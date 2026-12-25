//! Command admission, lifecycle, events, tick and runtime tests.

use super::*;
use crate::helpers::*;
use rhetsim_core::host::{ExitKind, ExitRequest};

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
    session.run().unwrap();
    session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    let outcomes = session.drain_commands();
    assert!(outcomes[0].result.is_ok());
}

#[test]
fn mutating_is_aborted_after_shutdown() {
    let mut session = session_with(|registry| registry.register(Mutate).unwrap());
    session.run().unwrap();
    session
        .submit(Audience::Dev, "mutate", Value::Null)
        .unwrap();
    session.shutdown().unwrap();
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
    session.run().unwrap();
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
    session.run().unwrap();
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
    session.run().unwrap();
    session
        .submit(Audience::User, "shutdown", Value::Null)
        .unwrap();
    session.tick(10).unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    assert_eq!(session.now_ns(), None);
}

#[test]
fn failed_start_keeps_session_not_running_and_records_error() {
    let state = std::sync::Arc::new(std::sync::Mutex::new(ScriptedState::default()));
    let mut runtime = ScriptedRuntime::new();
    runtime.state = std::sync::Arc::clone(&state);
    runtime.start_error = Some("start failed".to_string());
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    let error = session.run().expect_err("start must fail");
    assert_eq!(error.to_string(), "start failed");
    assert_eq!(session.state(), SessionState::Created);
    assert!(session
        .events()
        .iter()
        .any(|event| event.kind == "session.error"
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("operation=start"))));
}

#[test]
fn stop_error_is_propagated_without_swallowing_state() {
    let mut runtime = ScriptedRuntime::new();
    runtime.stop_error = Some("stop failed".to_string());
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    session.run().unwrap();
    let error = session.stop().expect_err("stop must fail");
    assert_eq!(error.to_string(), "stop failed");
    assert_eq!(session.state(), SessionState::Running);
}

#[test]
fn graceful_shutdown_requests_guest_poweroff_and_waits_for_exit() {
    let mut runtime = ScriptedRuntime::new();
    runtime.poweroff_supported = true;
    runtime.exit_after_grace_steps = Some((
        2,
        ExitRequest {
            kind: ExitKind::PowerOff,
            code: None,
        },
    ));
    let state = std::sync::Arc::clone(&runtime.state);
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    session.run().unwrap();
    session.shutdown().unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    let state = state.lock().unwrap();
    assert_eq!(state.poweroff_requests, 1);
    assert_eq!(state.grace_steps, 2);
    assert_eq!(state.stopped, 1);
    assert!(state.finished);
    drop(state);
    let events = session.events();
    assert!(events.iter().any(|event| event.kind == "session.shutdown"
        && event
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("request=poweroff"))));
    assert!(events.iter().any(|event| event.kind == "session.guest_exit"
        && event
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("kind=poweroff"))));
    assert!(!events.iter().any(|event| event.kind == "session.shutdown"
        && event
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("reason=timeout"))));
}

#[test]
fn shutdown_timeout_forces_stop_after_deterministic_steps() {
    let mut runtime = ScriptedRuntime::new();
    runtime.poweroff_supported = true;
    let state = std::sync::Arc::clone(&runtime.state);
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    session.run().unwrap();
    session.shutdown().unwrap();
    assert_eq!(session.state(), SessionState::Destroyed);
    let state = state.lock().unwrap();
    assert_eq!(state.grace_steps, SHUTDOWN_TIMEOUT_STEPS);
    assert_eq!(state.stopped, 1);
    drop(state);
    assert!(session
        .events()
        .iter()
        .any(|event| event.kind == "session.shutdown"
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("mode=force reason=timeout"))));
}

#[test]
fn shutdown_without_poweroff_support_forces_stop() {
    let runtime = ScriptedRuntime::new();
    let state = std::sync::Arc::clone(&runtime.state);
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    session.run().unwrap();
    session.shutdown().unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.grace_steps, 0);
    assert_eq!(state.poweroff_requests, 1);
    drop(state);
    assert!(session
        .events()
        .iter()
        .any(|event| event.kind == "session.shutdown"
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("result=unsupported mode=force"))));
}

#[test]
fn guest_failure_exit_sets_exit_code_and_is_idempotent() {
    let mut runtime = ScriptedRuntime::new();
    runtime.pending_exit = Some(ExitRequest {
        kind: ExitKind::Failure,
        code: Some(7),
    });
    let state = std::sync::Arc::clone(&runtime.state);
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    session.run().unwrap();
    let exit = session.take_exit_request().expect("guest failure");
    assert_eq!(exit.kind, ExitKind::Failure);
    assert_eq!(exit.code, Some(7));
    assert_eq!(session.exit_code(), 1);
    assert!(session
        .events()
        .iter()
        .any(|event| event.kind == "session.guest_exit"
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("kind=failure code=7"))));
    session.shutdown().unwrap();
    let events = session.events().len();
    session.shutdown().unwrap();
    assert_eq!(session.events().len(), events);
    assert_eq!(state.lock().unwrap().grace_steps, 0);
}

#[test]
fn shutdown_finish_error_is_reported_and_still_destroys() {
    let mut runtime = ScriptedRuntime::new();
    runtime.finish_error = Some("finish failed".to_string());
    let mut session = Session::with_builtins();
    session.attach_runtime(Box::new(runtime));
    session.run().unwrap();
    let error = session.shutdown().expect_err("finish error must surface");
    assert!(error.to_string().contains("finish failed"), "{error}");
    assert_eq!(session.state(), SessionState::Destroyed);
}

struct HotplugRuntime {
    completions: Vec<rhetsim_control::SlotCompletion>,
}

impl SessionRuntime for HotplugRuntime {
    fn start(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), rhetsim_control::OrchestrationError> {
        Ok(())
    }

    fn step(&mut self, budget_ns: u64) -> Result<u64, rhetsim_control::OrchestrationError> {
        Ok(budget_ns)
    }

    fn now_ns(&self) -> u64 {
        0
    }

    fn reset_requested(&mut self) -> bool {
        false
    }

    fn hotplug_step(&mut self) -> Vec<rhetsim_control::SlotCompletion> {
        std::mem::take(&mut self.completions)
    }
}

#[test]
fn internal_hotplug_completion_does_not_collide_with_request_id_zero() {
    use rhetsim_control::{RequestId, SlotPowerState, SlotPresence, SlotSnapshot};
    use rhetsim_control::{SlotAttention, SlotCompletion, SlotLifecycle, SlotOutcome};
    let mut session = Session::with_builtins();
    let state = SlotSnapshot {
        id: "slot0".to_string(),
        template: "endpoint".to_string(),
        domain: None,
        bdf: None,
        intx: None,
        window: None,
        presence: SlotPresence::Absent,
        power: SlotPowerState::Off,
        attention: SlotAttention::Idle,
        state: SlotLifecycle::Absent,
        child_kind: None,
        pending_action: None,
    };
    session.attach_runtime(Box::new(HotplugRuntime {
        completions: vec![SlotCompletion {
            request_id: None,
            slot: "slot0".to_string(),
            action: "ready".to_string(),
            outcome: SlotOutcome::Completed,
            detail: "domain ready".to_string(),
            forced: false,
            state,
        }],
    }));
    session.run().unwrap();
    let id = session
        .submit(Audience::User, "status", Value::Null)
        .unwrap();
    assert_eq!(id.0, 0, "first user command id is zero");
    session.tick(1).unwrap();
    let events = session.take_events();
    let ready = events
        .iter()
        .find(|event| event.kind == "slot.ready")
        .expect("slot.ready event");
    assert_eq!(
        ready.request_id, None,
        "internal completion must not be correlated with cmd-0"
    );
    assert!(events
        .iter()
        .filter(|event| event.kind == "slot.ready")
        .all(|event| event.request_id != Some(RequestId(0))));
}

#[test]
fn command_queue_and_event_buffer_are_bounded() {
    let mut session = session_with(|registry| registry.register(Query).unwrap());
    for _ in 0..MAX_PENDING_COMMANDS {
        session
            .submit(Audience::User, "query", Value::Null)
            .expect("within queue bound");
    }
    let error = session
        .submit(Audience::User, "query", Value::Null)
        .expect_err("queue full");
    assert!(matches!(
        error,
        CommandError::QueueFull { limit } if limit == MAX_PENDING_COMMANDS
    ));

    let mut session = Session::with_builtins();
    for index in 0..MAX_SESSION_EVENTS + 3 {
        session.emit_event("test", Audience::User, Some(format!("e{index}")));
    }
    assert_eq!(session.events().len(), MAX_SESSION_EVENTS);
    assert_eq!(session.events_dropped(), 3);
    assert_eq!(session.events()[0].detail.as_deref(), Some("e3"));
    session
        .submit(Audience::User, "status", Value::Null)
        .expect("status query admitted");
    let outcomes = session.drain_commands();
    assert_eq!(
        outcomes[0].result.as_ref().unwrap()["events_dropped"],
        json!(3)
    );
}
