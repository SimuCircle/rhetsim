//! CLI/environment adapter for the runtime MTTCG engine.
//!
//! Parses CLI/environment knobs into the runtime `MttcgConfig`; the runtime
//! provides the shared platform and per-CPU adapters.

use crate::cli::args::ParsedArgs;
use rhetsim_core::diag::env as env_names;

pub(crate) use rhetsim_runtime::mttcg::{MttcgClock, MttcgConfig, MttcgMode, DEFAULT_SLICE};

/// Parse the MTTCG CLI/environment knobs into runtime configuration.
pub(crate) fn config_from_args(parsed: &ParsedArgs) -> Result<MttcgConfig, String> {
    let enabled = parsed.flag("--mttcg")
        || std::env::var(env_names::MTTCG)
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

    let mode_text = parsed
        .str("--mttcg-mode")
        .or_else(|| std::env::var(env_names::MTTCG_MODE).ok());
    let mode = match mode_text.as_deref() {
        None => None,
        Some("safe") => Some(MttcgMode::Safe),
        Some("fast") => {
            return Err(
                "MTTCG fast mode was removed (MTTCG always uses the locked memory path); use --mttcg-mode safe"
                    .to_string(),
            )
        }
        Some(other) => {
            return Err(format!(
                "invalid MTTCG mode '{other}' (expected safe)"
            ))
        }
    };

    let slice = match parsed.str("--mttcg-slice") {
        Some(value) => value
            .parse::<u64>()
            .map_err(|_| format!("invalid --mttcg-slice '{value}'"))?,
        None => std::env::var(env_names::MTTCG_SLICE)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(DEFAULT_SLICE),
    }
    .max(1);

    let clock_text = parsed
        .str("--mttcg-clock")
        .or_else(|| std::env::var(env_names::MTTCG_CLOCK).ok());
    let clock = match clock_text.as_deref() {
        None | Some("div") => MttcgClock::Div,
        Some("aggregate") => MttcgClock::Aggregate,
        Some(other) => {
            return Err(format!(
                "invalid MTTCG clock '{other}' (expected div or aggregate)"
            ))
        }
    };

    Ok(MttcgConfig {
        enabled,
        mode,
        clock,
        slice,
    })
}
