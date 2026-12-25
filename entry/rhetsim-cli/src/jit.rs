use crate::cli::{args::ParsedArgs, CliError};
use rhetsim_core::diag::env as env_names;

pub(crate) fn hot_threshold(parsed: &ParsedArgs) -> Result<Option<u32>, CliError> {
    if let Some(value) = parsed.opt_num_checked("--jit-hot-threshold")? {
        if value == 0 || value > u64::from(u32::MAX) {
            return Err(CliError::usage(
                "--jit-hot-threshold must be 1..=4294967295",
            ));
        }
        return Ok(Some(value as u32));
    }
    let Some(raw) = std::env::var_os(env_names::JIT_HOT) else {
        return Ok(None);
    };
    let text = raw.to_string_lossy();
    let value = text
        .trim()
        .parse::<u32>()
        .map_err(|_| CliError::usage(format!("invalid {} '{text}'", env_names::JIT_HOT)))?;
    if value == 0 {
        return Err(CliError::usage(format!(
            "{} must be 1..=4294967295",
            env_names::JIT_HOT
        )));
    }
    tracing::warn!(
        target: "cli",
        threshold = value,
        "use --jit-hot-threshold instead of RHETSIM_JIT_HOT"
    );
    Ok(Some(value))
}
