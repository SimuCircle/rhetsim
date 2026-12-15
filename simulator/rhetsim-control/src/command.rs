//! Typed command registry and audience metadata.

use crate::session::{Session, SessionState};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// Who may submit/see a command or event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Audience {
    /// Interactive user monitor.
    User,
    /// Developer monitor.
    Dev,
}

impl Audience {
    /// Whether a channel with this audience may use an item requiring
    /// `required`.
    pub fn allows(self, required: Audience) -> bool {
        self >= required
    }
}

/// Command class for the admission matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandClass {
    /// Read-only query.
    Query,
    /// Lifecycle command (`run`/`stop`/`shutdown`).
    Lifecycle,
    /// Topology/power mutation.
    Mutating,
    /// Local IP library mutation (independent of session state).
    Library,
    /// Guest console data path.
    Console,
}

/// Command request identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u64);

impl fmt::Display for RequestId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// Command failure.
#[derive(Debug)]
pub enum CommandError {
    /// Unknown command name.
    UnknownCommand(String),
    /// A command with this name is already registered.
    DuplicateCommand(&'static str),
    /// The submitting channel is not allowed to use this command.
    AudienceDenied {
        /// Audience required by the command.
        required: Audience,
    },
    /// The current Session state does not admit this command.
    AdmissionDenied {
        /// Current state.
        state: SessionState,
        /// Command class.
        class: CommandClass,
    },
    /// A queued mutation was aborted by shutdown.
    Aborted {
        /// Command name.
        name: &'static str,
    },
    /// Arguments did not match the command's typed schema.
    InvalidArgs(String),
    /// The handler failed.
    Handler(String),
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandError::UnknownCommand(name) => write!(formatter, "unknown command '{name}'"),
            CommandError::DuplicateCommand(name) => {
                write!(formatter, "command '{name}' is already registered")
            }
            CommandError::AudienceDenied { required } => {
                write!(formatter, "command requires {required:?} audience")
            }
            CommandError::AdmissionDenied { state, class } => {
                write!(
                    formatter,
                    "command ({class:?}) is not admitted in state {state:?}"
                )
            }
            CommandError::Aborted { name } => {
                write!(formatter, "command '{name}' was aborted by shutdown")
            }
            CommandError::InvalidArgs(error) => write!(formatter, "invalid arguments: {error}"),
            CommandError::Handler(error) => write!(formatter, "command failed: {error}"),
        }
    }
}

impl std::error::Error for CommandError {}

/// A typed command.
pub trait TypedCommand: Send + Sync {
    /// Deserialized arguments.
    type Args: DeserializeOwned;
    /// Serialized result.
    type Output: Serialize;

    /// Stable command name.
    fn name(&self) -> &'static str;
    /// Audience required to submit the command.
    fn audience(&self) -> Audience;
    /// Admission class.
    fn class(&self) -> CommandClass;
    /// Execute against the Session.
    fn run(&self, session: &mut Session, args: Self::Args) -> Result<Self::Output, CommandError>;
}

pub(crate) trait CommandEntry: Send + Sync {
    fn name(&self) -> &'static str;
    fn audience(&self) -> Audience;
    fn class(&self) -> CommandClass;
    fn execute(&self, session: &mut Session, args: Value) -> Result<Value, CommandError>;
}

struct TypedEntry<C: TypedCommand>(C);

impl<C: TypedCommand + 'static> CommandEntry for TypedEntry<C> {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn audience(&self) -> Audience {
        self.0.audience()
    }

    fn class(&self) -> CommandClass {
        self.0.class()
    }

    fn execute(&self, session: &mut Session, args: Value) -> Result<Value, CommandError> {
        let args: C::Args = serde_json::from_value(args)
            .map_err(|error| CommandError::InvalidArgs(error.to_string()))?;
        let output = self.0.run(session, args)?;
        serde_json::to_value(output).map_err(|error| CommandError::Handler(error.to_string()))
    }
}

/// Registry of typed commands, keyed by name.
#[derive(Default)]
pub struct CommandRegistry {
    entries: BTreeMap<&'static str, Arc<dyn CommandEntry>>,
}

impl CommandRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a typed command.
    pub fn register<C: TypedCommand + 'static>(&mut self, command: C) -> Result<(), CommandError> {
        let name = command.name();
        if self.entries.contains_key(name) {
            return Err(CommandError::DuplicateCommand(name));
        }
        self.entries.insert(name, Arc::new(TypedEntry(command)));
        Ok(())
    }

    /// Look up an entry as a type-erased handle.
    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn CommandEntry>> {
        self.entries.get(name).cloned()
    }

    /// Registered command names, sorted.
    pub fn names(&self) -> Vec<&'static str> {
        self.entries.keys().copied().collect()
    }

    /// Whether no commands are registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DevCommand;

    impl TypedCommand for DevCommand {
        type Args = ();
        type Output = &'static str;

        fn name(&self) -> &'static str {
            "dev-only"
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

    #[test]
    fn registry_rejects_duplicates_and_lists_names() {
        let mut registry = CommandRegistry::new();
        registry.register(DevCommand).unwrap();
        assert!(registry.register(DevCommand).is_err());
        assert_eq!(registry.names(), vec!["dev-only"]);
    }
}
