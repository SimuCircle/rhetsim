//! Architecture-neutral CPU profile registry.
//!
//! Profiles are static Rust tables per architecture. The common
//! [`CpuProfileDesc`] is what manifest, validator and DTB code consume;
//! per-architecture modules own the profile tables and extension details.

pub mod aarch64;
pub mod arm;
pub mod riscv;

pub use riscv::{CpuProfile, IsaExtensions, RiscvCpuType};

/// CPU architecture family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CpuArch {
    Riscv,
    Arm,
    Aarch64,
    X86,
}

impl CpuArch {
    /// Stable architecture name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Riscv => "riscv",
            Self::Arm => "arm",
            Self::Aarch64 => "aarch64",
            Self::X86 => "x86",
        }
    }

    /// Config key carrying a CPU profile selector for this architecture.
    ///
    /// Returns `None` for architectures without a static profile table.
    pub const fn profile_key(self) -> Option<&'static str> {
        match self {
            Self::Riscv => Some("cpu_type"),
            Self::Arm | Self::Aarch64 => Some("cpu"),
            Self::X86 => None,
        }
    }

    /// Whether this architecture currently has a static profile table.
    pub const fn has_profiles(self) -> bool {
        matches!(self, Self::Riscv)
    }

    /// Map a component kind to its CPU architecture.
    pub fn from_unit_kind(kind: &str) -> Option<Self> {
        match kind {
            "rhetsim-cpu-riscv" => Some(Self::Riscv),
            "rhetsim-cpu-arm" => Some(Self::Arm),
            "rhetsim-cpu-aarch64" => Some(Self::Aarch64),
            "rhetsim-cpu-x86" => Some(Self::X86),
            _ => None,
        }
    }

    /// Parse an architecture name.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "riscv" | "riscv64" | "rv64" => Ok(Self::Riscv),
            "arm" => Ok(Self::Arm),
            "aarch64" => Ok(Self::Aarch64),
            "x86" | "x86_64" => Ok(Self::X86),
            other => Err(format!(
                "unknown CPU architecture '{other}' (known: riscv, arm, aarch64, x86)"
            )),
        }
    }
}

type ValidateFn = fn(&CpuProfileDesc) -> Result<(), String>;

/// Architecture-neutral description of one CPU profile.
#[derive(Clone, Copy, Debug)]
pub struct CpuProfileDesc {
    pub arch: CpuArch,
    pub name: &'static str,
    pub vendor: &'static str,
    pub dts_isa: &'static str,
    pub dts_compatible: &'static [&'static str],
    pub mvendorid: u64,
    pub marchid: u64,
    pub mimpid: u64,
    validate: ValidateFn,
}

impl CpuProfileDesc {
    /// Reject a profile whose declared features are not implemented.
    pub fn ensure_implemented(&self) -> Result<(), String> {
        (self.validate)(self)
    }
}

impl PartialEq for CpuProfileDesc {
    fn eq(&self, other: &Self) -> bool {
        self.arch == other.arch && self.name == other.name
    }
}

impl Eq for CpuProfileDesc {}

/// Look up a CPU profile by architecture and model name or alias.
pub fn lookup(arch: CpuArch, model: &str) -> Result<CpuProfileDesc, String> {
    match arch {
        CpuArch::Riscv => riscv::lookup(model),
        CpuArch::Arm => arm::lookup(model),
        CpuArch::Aarch64 => aarch64::lookup(model),
        CpuArch::X86 => Err("x86 uses host CPU profiles; no static profile table".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_returns_generic_riscv_descriptor() {
        let profile = lookup(CpuArch::Riscv, "c908-full").expect("riscv profile");
        assert_eq!(profile.arch, CpuArch::Riscv);
        assert_eq!(profile.name, "thead-c908-full");
        assert_eq!(profile.vendor, "T-Head");
        assert!(profile.dts_isa.starts_with("rv64imafdc_"));
        assert_eq!(profile, RiscvCpuType::THeadC908Full.profile().desc());
        assert!(profile.ensure_implemented().is_ok());
    }

    #[test]
    fn lookup_unknown_profile_is_an_error() {
        let error = lookup(CpuArch::Riscv, "not-a-cpu").expect_err("unknown profile");
        assert!(error.contains("unknown RISC-V CPU type"), "{error}");
    }

    #[test]
    fn reserved_architectures_report_no_profiles() {
        for arch in [CpuArch::Arm, CpuArch::Aarch64] {
            let error = lookup(arch, "cortex-a53").expect_err("reserved");
            assert!(error.contains("no "), "{error}");
            assert!(!arch.has_profiles());
        }
        assert!(lookup(CpuArch::X86, "host").is_err());
        assert_eq!(CpuArch::Riscv.profile_key(), Some("cpu_type"));
        assert_eq!(CpuArch::Aarch64.profile_key(), Some("cpu"));
        assert_eq!(CpuArch::X86.profile_key(), None);
    }

    #[test]
    fn unit_kinds_map_to_architectures() {
        assert_eq!(
            CpuArch::from_unit_kind("rhetsim-cpu-riscv"),
            Some(CpuArch::Riscv)
        );
        assert_eq!(
            CpuArch::from_unit_kind("rhetsim-cpu-arm"),
            Some(CpuArch::Arm)
        );
        assert_eq!(
            CpuArch::from_unit_kind("rhetsim-cpu-aarch64"),
            Some(CpuArch::Aarch64)
        );
        assert_eq!(
            CpuArch::from_unit_kind("rhetsim-cpu-x86"),
            Some(CpuArch::X86)
        );
        assert_eq!(CpuArch::from_unit_kind("rhetsim-io-uart"), None);
        assert_eq!(CpuArch::parse("rv64").unwrap(), CpuArch::Riscv);
        assert_eq!(CpuArch::parse("aarch64").unwrap(), CpuArch::Aarch64);
        assert!(CpuArch::parse("mips").is_err());
    }
}
