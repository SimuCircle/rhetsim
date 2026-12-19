//! ARM / AArch64 CPU profiles owned by the CPU component.
//!
//! Profiles separate the advertised CPU model from the simulator's AArch64
//! execution baseline. RhetSim's own AArch64 profile is the default; Cortex-A
//! compatibility profiles describe the model string exposed through the
//! generated device tree.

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

/// Immutable description of one AArch64 CPU profile.
#[derive(Clone, Copy, Debug)]
pub struct ArmProfile {
    /// Canonical profile name.
    pub name: &'static str,
    /// Profile vendor.
    pub vendor: &'static str,
    /// Device-tree `compatible` string for this profile.
    pub compatible: &'static str,
    /// ISA architecture level.
    pub architecture: &'static str,
}

const RHETSIM_AARCH64_PROFILE: ArmProfile = ArmProfile {
    name: "rhetsim-aarch64",
    vendor: "RhetSim",
    compatible: "arm,cortex-a53",
    architecture: "armv8-a",
};

const CORTEX_A53_PROFILE: ArmProfile = ArmProfile {
    name: "cortex-a53",
    vendor: "Arm",
    compatible: "arm,cortex-a53",
    architecture: "armv8-a",
};

const CORTEX_A57_PROFILE: ArmProfile = ArmProfile {
    name: "cortex-a57",
    vendor: "Arm",
    compatible: "arm,cortex-a57",
    architecture: "armv8-a",
};

const CORTEX_A72_PROFILE: ArmProfile = ArmProfile {
    name: "cortex-a72",
    vendor: "Arm",
    compatible: "arm,cortex-a72",
    architecture: "armv8-a",
};

/// Supported AArch64 CPU profile selectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArmCpuType {
    /// RhetSim's AArch64 baseline profile (default).
    #[default]
    RhetSimAarch64,
    /// Arm Cortex-A53 compatibility profile.
    CortexA53,
    /// Arm Cortex-A57 compatibility profile.
    CortexA57,
    /// Arm Cortex-A72 compatibility profile.
    CortexA72,
}

impl ArmCpuType {
    /// All registered AArch64 profiles.
    pub const ALL: &'static [Self] = &[
        Self::RhetSimAarch64,
        Self::CortexA53,
        Self::CortexA57,
        Self::CortexA72,
    ];

    /// Parse a profile selector or alias.
    pub fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("rhetsim-aarch64")
            || value.eq_ignore_ascii_case("aarch64")
            || value.eq_ignore_ascii_case("armv8-a")
        {
            Ok(Self::RhetSimAarch64)
        } else if value.eq_ignore_ascii_case("cortex-a53")
            || value.eq_ignore_ascii_case("a53")
            || value.eq_ignore_ascii_case("arm,cortex-a53")
        {
            Ok(Self::CortexA53)
        } else if value.eq_ignore_ascii_case("cortex-a57")
            || value.eq_ignore_ascii_case("a57")
            || value.eq_ignore_ascii_case("arm,cortex-a57")
        {
            Ok(Self::CortexA57)
        } else if value.eq_ignore_ascii_case("cortex-a72")
            || value.eq_ignore_ascii_case("a72")
            || value.eq_ignore_ascii_case("arm,cortex-a72")
        {
            Ok(Self::CortexA72)
        } else {
            Err(format!(
                "unknown AArch64 CPU profile '{value}' (known: {})",
                Self::ALL
                    .iter()
                    .map(|profile| profile.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }

    /// Profile metadata.
    pub const fn profile(self) -> &'static ArmProfile {
        match self {
            Self::RhetSimAarch64 => &RHETSIM_AARCH64_PROFILE,
            Self::CortexA53 => &CORTEX_A53_PROFILE,
            Self::CortexA57 => &CORTEX_A57_PROFILE,
            Self::CortexA72 => &CORTEX_A72_PROFILE,
        }
    }

    /// Canonical profile name.
    pub const fn name(self) -> &'static str {
        self.profile().name
    }

    /// Accepted selector aliases for this profile.
    pub const fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::RhetSimAarch64 => &["aarch64", "armv8-a"],
            Self::CortexA53 => &["a53"],
            Self::CortexA57 => &["a57"],
            Self::CortexA72 => &["a72"],
        }
    }

    /// Device-tree compatible string.
    pub const fn compatible(self) -> &'static str {
        self.profile().compatible
    }

    /// Serializable tooling descriptor.
    pub fn descriptor(self) -> ProfileDescriptor {
        let profile = self.profile();
        ProfileDescriptor::new(
            profile.name,
            self.aliases(),
            format!("{} — {}", profile.vendor, profile.architecture),
        )
    }
}

/// Look up a profile by family and model name.
pub fn lookup(family: ArmProfileFamily, model: &str) -> Result<&'static str, String> {
    match family {
        ArmProfileFamily::Arm => Err(format!(
            "no {} CPU profiles are registered (requested '{model}')",
            family.name()
        )),
        ArmProfileFamily::Aarch64 => ArmCpuType::parse(model).map(ArmCpuType::name),
    }
}

/// Tooling descriptors for registered ARM/AArch64 profiles.
pub fn profile_descriptors() -> Vec<ProfileDescriptor> {
    ArmCpuType::ALL
        .iter()
        .map(|profile| profile.descriptor())
        .collect()
}
