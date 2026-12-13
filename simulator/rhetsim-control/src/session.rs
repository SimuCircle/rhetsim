//! Session state, command queue and events.
//!
//! 5B.1 is the control-plane skeleton: commands queue and are admitted at a
//! step boundary, but no platform/scheduler is attached yet.

use crate::command::{
    Audience, CommandClass, CommandEntry, CommandError, CommandRegistry, RequestId, TypedCommand,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;

/// Session lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// Created, not running yet.
    Created,
    /// Running.
    Running,
    /// Frozen at a step boundary.
    Stopped,
    /// Shutdown in progress.
    ShuttingDown,
    /// Destroyed; only queries remain.
    Destroyed,
}

fn state_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Created => "created",
        SessionState::Running => "running",
        SessionState::Stopped => "stopped",
        SessionState::ShuttingDown => "shutting_down",
        SessionState::Destroyed => "destroyed",
    }
}

struct PendingCommand {
    id: RequestId,
    name: &'static str,
    args: Value,
    channel: Audience,
}

/// Result of applying one queued command.
pub struct CommandOutcome {
    /// Request id.
    pub request_id: RequestId,
    /// Command name.
    pub name: &'static str,
    /// Typed result as JSON.
    pub result: Result<Value, CommandError>,
}

/// One control-plane event.
#[derive(Clone, Debug)]
pub struct SessionEvent {
    /// Monotonic event sequence.
    pub seq: u64,
    /// Step at which the event was produced.
    pub step: u64,
    /// Audience allowed to see the event.
    pub audience: Audience,
    /// Related request id.
    pub request_id: Option<RequestId>,
    /// Event kind.
    pub kind: &'static str,
}

/// Session owning the command queue and lifecycle state.
pub struct Session {
    state: SessionState,
    step: u64,
    next_request_id: u64,
    registry: Arc<CommandRegistry>,
    queue: VecDeque<PendingCommand>,
    events: Vec<SessionEvent>,
    event_seq: u64,
}

impl Session {
    /// Create a session with `registry`.
    pub fn new(registry: CommandRegistry) -> Self {
        Self {
            state: SessionState::Created,
            step: 0,
            next_request_id: 0,
            registry: Arc::new(registry),
            queue: VecDeque::new(),
            events: Vec::new(),
            event_seq: 0,
        }
    }

    /// Create a session with the built-in lifecycle/status commands.
    pub fn with_builtins() -> Self {
        let mut registry = CommandRegistry::new();
        registry
            .register(StopCommand)
            .expect("built-in stop command must register");
        registry
            .register(RunCommand)
            .expect("built-in run command must register");
        registry
            .register(ShutdownCommand)
            .expect("built-in shutdown command must register");
        registry
            .register(StatusCommand)
            .expect("built-in status command must register");
        Self::new(registry)
    }

    /// Current lifecycle state.
    pub fn state(&self) -> SessionState {
        self.state
    }

    /// Current step.
    pub fn step(&self) -> u64 {
        self.step
    }

    /// Number of queued commands.
    pub fn queued_commands(&self) -> usize {
        self.queue.len()
    }

    /// Registered commands.
    pub fn command_names(&self) -> Vec<&'static str> {
        self.registry.names()
    }

    /// Submit a command for the next step boundary.
    pub fn submit(
        &mut self,
        channel: Audience,
        name: &str,
        args: Value,
    ) -> Result<RequestId, CommandError> {
        let entry = self
            .registry
            .get(name)
            .ok_or_else(|| CommandError::UnknownCommand(name.to_string()))?;
        if !channel.allows(entry.audience()) {
            return Err(CommandError::AudienceDenied {
                required: entry.audience(),
            });
        }
        let id = RequestId(self.next_request_id);
        self.next_request_id += 1;
        self.queue.push_back(PendingCommand {
            id,
            name: entry.name(),
            args,
            channel,
        });
        Ok(id)
    }

    /// Advance one step and apply all queued commands in order.
    pub fn advance_step(&mut self) -> Vec<CommandOutcome> {
        self.step += 1;
        self.drain_commands()
    }

    /// Apply all queued commands in order.
    pub fn drain_commands(&mut self) -> Vec<CommandOutcome> {
        let mut outcomes = Vec::new();
        while let Some(pending) = self.queue.pop_front() {
            outcomes.push(self.apply(pending));
        }
        outcomes
    }

    /// Drain control events.
    pub fn take_events(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.events)
    }

    /// Borrow control events.
    pub fn events(&self) -> &[SessionEvent] {
        &self.events
    }

    /// Stop a running session (idempotent).
    pub fn stop(&mut self) {
        if self.state == SessionState::Running {
            self.state = SessionState::Stopped;
        }
    }

    /// Resume a created/stopped session.
    pub fn run(&mut self) {
        if matches!(self.state, SessionState::Created | SessionState::Stopped) {
            self.state = SessionState::Running;
        }
    }

    /// Shut the session down (skeleton: transitions straight to Destroyed).
    pub fn shutdown(&mut self) {
        if self.state != SessionState::Destroyed {
            self.state = SessionState::ShuttingDown;
            self.state = SessionState::Destroyed;
        }
    }

    fn apply(&mut self, pending: PendingCommand) -> CommandOutcome {
        let result = self.execute_pending(&pending);
        let kind = if result.is_ok() {
            "command.completed"
        } else {
            "command.failed"
        };
        self.push_event(kind, pending.channel, Some(pending.id));
        CommandOutcome {
            request_id: pending.id,
            name: pending.name,
            result,
        }
    }

    fn execute_pending(&mut self, pending: &PendingCommand) -> Result<Value, CommandError> {
        let entry = self
            .registry
            .get(pending.name)
            .ok_or_else(|| CommandError::UnknownCommand(pending.name.to_string()))?;
        if !pending.channel.allows(entry.audience()) {
            return Err(CommandError::AudienceDenied {
                required: entry.audience(),
            });
        }
        if matches!(
            self.state,
            SessionState::ShuttingDown | SessionState::Destroyed
        ) && entry.class() == CommandClass::Mutating
        {
            return Err(CommandError::Aborted {
                name: entry.name(),
            });
        }
        self.admit(entry.as_ref())?;
        entry.execute(self, pending.args.clone())
    }

    fn admit(&self, entry: &dyn CommandEntry) -> Result<(), CommandError> {
        let class = entry.class();
        let name = entry.name();
        let allowed = match self.state {
            SessionState::Running => true,
            SessionState::Stopped => !matches!(class, CommandClass::Mutating | CommandClass::Console),
            SessionState::ShuttingDown => {
                class == CommandClass::Query
                    || (class == CommandClass::Lifecycle && matches!(name, "stop" | "shutdown"))
            }
            SessionState::Created | SessionState::Destroyed => class == CommandClass::Query,
        };
        if allowed {
            Ok(())
        } else {
            Err(CommandError::AdmissionDenied {
                state: self.state,
                class,
            })
        }
    }

    fn push_event(&mut self, kind: &'static str, audience: Audience, request_id: Option<RequestId>) {
        self.event_seq += 1;
        self.events.push(SessionEvent {
            seq: self.event_seq,
            step: self.step,
            audience,
            request_id,
            kind,
        });
    }
}

struct StopCommand;

impl TypedCommand for StopCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "stop"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        session.stop();
        Ok(state_name(session.state()).to_string())
    }
}

struct RunCommand;

impl TypedCommand for RunCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "run"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        session.run();
        Ok(state_name(session.state()).to_string())
    }
}

struct ShutdownCommand;

impl TypedCommand for ShutdownCommand {
    type Args = ();
    type Output = String;

    fn name(&self) -> &'static str {
        "shutdown"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Lifecycle
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        session.shutdown();
        Ok(state_name(session.state()).to_string())
    }
}

#[derive(Serialize)]
struct Status {
    state: &'static str,
    step: u64,
    queued: usize,
}

struct StatusCommand;

impl TypedCommand for StatusCommand {
    type Args = ();
    type Output = Status;

    fn name(&self) -> &'static str {
        "status"
    }

    fn audience(&self) -> Audience {
        Audience::User
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        Ok(Status {
            state: state_name(session.state()),
            step: session.step(),
            queued: session.queued_commands(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{CommandError, TypedCommand};
    use serde_json::json;

    struct Mutate;

    impl TypedCommand for Mutate {
        type Args = ();
        type Output = &'static str;

        fn name(&self) -> &'static str {
            "mutate"
        }

        fn audience(&self) -> Audience {
            Audience::Dev
        }

        fn class(&self) -> CommandClass {
            CommandClass::Mutating
        }

        fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
            Ok("mutated")
        }
    }

    struct Query;

    impl TypedCommand for Query {
        type Args = ();
        type Output = &'static str;

        fn name(&self) -> &'static str {
            "query"
        }

        fn audience(&self) -> Audience {
            Audience::User
        }

        fn class(&self) -> CommandClass {
            CommandClass::Query
        }

        fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
            Ok("ok")
        }
    }

    struct DevQuery;

    impl TypedCommand for DevQuery {
        type Args = ();
        type Output = &'static str;

        fn name(&self) -> &'static str {
            "dev-query"
        }

        fn audience(&self) -> Audience {
            Audience::Dev
        }

        fn class(&self) -> CommandClass {
            CommandClass::Query
        }

        fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
            Ok("ok")
        }
    }

    fn session_with(commands: impl FnOnce(&mut CommandRegistry)) -> Session {
        let mut registry = CommandRegistry::new();
        commands(&mut registry);
        Session::new(registry)
    }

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
        let first = session.submit(Audience::Dev, "mutate", Value::Null).unwrap();
        let second = session.submit(Audience::User, "query", Value::Null).unwrap();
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
        session.submit(Audience::Dev, "mutate", Value::Null).unwrap();
        let outcomes = session.drain_commands();
        assert!(outcomes[0].result.is_ok());
    }

    #[test]
    fn mutating_is_aborted_after_shutdown() {
        let mut session = session_with(|registry| registry.register(Mutate).unwrap());
        session.run();
        session.submit(Audience::Dev, "mutate", Value::Null).unwrap();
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
        assert_eq!(outcome[0].result.as_ref().unwrap()["state"], json!("stopped"));

        session.submit(Audience::User, "shutdown", Value::Null).unwrap();
        session.drain_commands();
        assert_eq!(session.state(), SessionState::Destroyed);
    }

    #[test]
    fn events_are_recorded_at_the_current_step() {
        let mut session = Session::with_builtins();
        session
            .submit(Audience::User, "run", Value::Null)
            .unwrap();
        session.advance_step();
        assert!(session.events().iter().all(|event| event.step == 1));
        let events = session.take_events();
        assert!(!events.is_empty());
        assert!(events[0].seq <= events.last().unwrap().seq);
    }
}
