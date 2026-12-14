//! Command-line interface: parsed arguments, logging and command dispatch.

pub(crate) mod args;
pub(crate) mod logging;

use std::fmt;

// Stable CLI exit codes:
//
// | Code | Meaning |
// |-----:|---------|
// | 0 | success |
// | 1 | runtime or startup failure (`CliError::Runtime`) |
// | 2 | usage or argument error (`CliError::Usage`) |
// | 3 | test-frontend skip/partial (`CliError::Skip`)

/// Runtime or startup failure.
pub(crate) const EXIT_RUNTIME: i32 = 1;
/// Usage or argument error.
pub(crate) const EXIT_USAGE: i32 = 2;
/// Test-frontend skip/partial exit code.
pub(crate) const EXIT_SKIP_PARTIAL: i32 = 3;

/// Which binary entry point is dispatching the shared frontend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binary {
    /// `rhetsim-cli` / `rhetsim` user binary.
    Cli,
    /// `rhetsim-test` test/CI binary.
    Test,
}

impl Binary {
    /// Canonical binary name used by generated option metadata and errors.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Cli => "rhetsim-cli",
            Self::Test => "rhetsim-test",
        }
    }

    /// Whether help shows developer/test options without `--help-all`.
    pub(crate) const fn includes_dev_help_by_default(self) -> bool {
        matches!(self, Self::Test)
    }
}

/// Stable CLI error carrying its exit-code class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CliError {
    /// Usage or argument error (exit 2).
    Usage(String),
    /// Runtime or startup failure (exit 1).
    Runtime(String),
    /// Test-frontend skip/partial (exit 3).
    Skip(String),
}

impl CliError {
    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    pub(crate) fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }

    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => EXIT_USAGE,
            Self::Runtime(_) => EXIT_RUNTIME,
            Self::Skip(_) => EXIT_SKIP_PARTIAL,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Usage(message) | Self::Runtime(message) | Self::Skip(message) => message,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CliError {}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::Runtime(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::Runtime(message.to_string())
    }
}

/// Construct a usage error (exit 2).
pub(crate) fn usage_error(message: impl Into<String>) -> CliError {
    CliError::usage(message)
}

/// Construct a runtime error (exit 1).
pub(crate) fn runtime_error(message: impl Into<String>) -> CliError {
    CliError::runtime(message)
}

/// Construct a test-frontend skip/partial error (exit 3).
pub(crate) fn skip_error(message: impl Into<String>) -> CliError {
    CliError::Skip(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_error_exit_codes_are_stable() {
        assert_eq!(CliError::usage("bad flag").exit_code(), 2);
        assert_eq!(CliError::runtime("boot failed").exit_code(), 1);
        assert_eq!(CliError::usage("bad flag").message(), "bad flag");
        assert_eq!(CliError::runtime("boot failed").message(), "boot failed");
        assert_eq!(CliError::from("io failure").exit_code(), 1);
        assert_eq!(usage_error("missing path").exit_code(), 2);
        assert_eq!(runtime_error("read failed").exit_code(), 1);
        assert_eq!(skip_error("not replayable").exit_code(), 3);
        assert_eq!(EXIT_SKIP_PARTIAL, 3);
        assert_eq!(Binary::Cli.key(), "rhetsim-cli");
        assert_eq!(Binary::Test.key(), "rhetsim-test");
        assert!(!Binary::Cli.includes_dev_help_by_default());
        assert!(Binary::Test.includes_dev_help_by_default());
    }
}
