//! AArch64 CPU profiles (reserved; no profiles are registered yet).

use super::CpuProfileDesc;

/// Look up an AArch64 CPU profile by model name.
pub fn lookup(model: &str) -> Result<CpuProfileDesc, String> {
    Err(format!(
        "no AArch64 CPU profiles are registered (requested '{model}')"
    ))
}
