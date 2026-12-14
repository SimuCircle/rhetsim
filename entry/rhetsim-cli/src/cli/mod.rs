//! Command-line interface: parsed arguments, logging and command dispatch.

pub(crate) mod args;
pub(crate) mod logging;

/// Runtime or startup failure.
pub(crate) const EXIT_RUNTIME: i32 = 1;
/// Usage or argument error.
pub(crate) const EXIT_USAGE: i32 = 2;

/// Print a usage error with the CLI prefix and exit 2.
pub(crate) fn usage_error(message: impl AsRef<str>) -> ! {
    eprintln!("rhetsim-cli: error: {}", message.as_ref());
    std::process::exit(EXIT_USAGE);
}

/// Print a runtime error with the CLI prefix and exit 1.
pub(crate) fn runtime_error(message: impl AsRef<str>) -> ! {
    eprintln!("rhetsim-cli: error: {}", message.as_ref());
    std::process::exit(EXIT_RUNTIME);
}
