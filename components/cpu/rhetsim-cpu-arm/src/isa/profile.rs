//! ARM / AArch64 CPU profiles (owned by the ARM CPU component).
//!
//! No ARM/AArch64 profiles are registered yet; the module is reserved for the
//! component-owned profile tables and tooling descriptors.

use rhetsim_kit::ProfileDescriptor;

/// ARM profile families.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmProfileFamily {
    /// 32-bit ARM.
    Arm,
    /// 64-bit AArch64.
    Aarch64,
}

impl ArmProfileFamily {
    /// Stable family name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Arm => "ARM",
            Self::Aarch64 => "AArch64",
        }
    }
}

/// Look up a profile by family and model name (reserved; none registered).
pub fn lookup(family: ArmProfileFamily, model: &str) -> Result<&'static str, String> {
    Err(format!(
        "no {} CPU profiles are registered (requested '{model}')",
        family.name()
    ))
}

/// Tooling descriptors for registered ARM/AArch64 profiles.
pub fn profile_descriptors() -> Vec<ProfileDescriptor> {
    Vec::new()
}
