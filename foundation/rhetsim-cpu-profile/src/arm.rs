//! ARM CPU profiles (reserved; no profiles are registered yet).

use super::CpuProfileDesc;

/// Look up an ARM CPU profile by model name.
pub fn lookup(model: &str) -> Result<CpuProfileDesc, String> {
    Err(format!(
        "no ARM CPU profiles are registered (requested '{model}')"
    ))
}
