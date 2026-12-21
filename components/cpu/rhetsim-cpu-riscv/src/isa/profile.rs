//! RISC-V CPU profiles owned by the CPU component.
//!
//! A profile separates what a real CPU declares from what this simulator
//! currently implements. Public profiles (SiFive U74 / T-Head C908) are
//! registered as alignment targets; only profiles whose declared extensions
//! are all implemented may be used to boot a guest.

use rhetsim_kit::ProfileDescriptor;

/// ISA extension bits used by CPU profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IsaExtensions(u64);

impl IsaExtensions {
    pub const NONE: Self = Self(0);
    pub const I: Self = Self(1 << 0);
    pub const M: Self = Self(1 << 1);
    pub const A: Self = Self(1 << 2);
    pub const F: Self = Self(1 << 3);
    pub const D: Self = Self(1 << 4);
    pub const C: Self = Self(1 << 5);
    pub const V: Self = Self(1 << 6);
    pub const S: Self = Self(1 << 7);
    pub const U: Self = Self(1 << 8);
    pub const ZICSR: Self = Self(1 << 9);
    pub const ZIFENCEI: Self = Self(1 << 10);
    pub const SSTC: Self = Self(1 << 11);
    pub const ZBA: Self = Self(1 << 12);
    pub const ZBB: Self = Self(1 << 13);
    pub const ZBC: Self = Self(1 << 14);
    pub const ZBS: Self = Self(1 << 15);
    pub const ZBKC: Self = Self(1 << 16);
    pub const ZKT: Self = Self(1 << 17);
    pub const ZICBOM: Self = Self(1 << 18);
    pub const ZICBOZ: Self = Self(1 << 19);
    pub const ZIHINTPAUSE: Self = Self(1 << 20);
    pub const SVINVAL: Self = Self(1 << 21);
    pub const SVNAPOT: Self = Self(1 << 22);
    pub const SVPBMT: Self = Self(1 << 23);
    pub const SSCOFPMF: Self = Self(1 << 24);
    pub const SMEPMP: Self = Self(1 << 25);
    pub const XTHEAD: Self = Self(1 << 26);
    pub const XTHEAD_SYNC: Self = Self(1 << 27);

    /// Set union, usable in constant profile definitions.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// True when every bit in `other` is present.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Remove every bit in `other`.
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// `misa` value for the single-letter extensions in this set.
    pub const fn misa(self) -> u64 {
        let mut bits = 2u64 << 62; // MXL=64
        if self.contains(Self::A) {
            bits |= 1 << 0;
        }
        // The ratified B extension is Zba + Zbb + Zbs; expose it when all
        // three are present (matches Spike for the same ISA string).
        if self.contains(Self::ZBA) && self.contains(Self::ZBB) && self.contains(Self::ZBS) {
            bits |= 1 << 1;
        }
        if self.contains(Self::C) {
            bits |= 1 << 2;
        }
        if self.contains(Self::D) {
            bits |= 1 << 3;
        }
        if self.contains(Self::F) {
            bits |= 1 << 5;
        }
        if self.contains(Self::I) {
            bits |= 1 << 8;
        }
        if self.contains(Self::M) {
            bits |= 1 << 12;
        }
        if self.contains(Self::S) {
            bits |= 1 << 18;
        }
        if self.contains(Self::U) {
            bits |= 1 << 20;
        }
        if self.contains(Self::V) {
            bits |= 1 << 21;
        }
        bits
    }

    /// Human-readable extension names, used in validation errors.
    pub fn names(self) -> Vec<&'static str> {
        const NAMES: &[(u64, &str)] = &[
            (1 << 0, "i"),
            (1 << 1, "m"),
            (1 << 2, "a"),
            (1 << 3, "f"),
            (1 << 4, "d"),
            (1 << 5, "c"),
            (1 << 6, "v"),
            (1 << 7, "s"),
            (1 << 8, "u"),
            (1 << 9, "zicsr"),
            (1 << 10, "zifencei"),
            (1 << 11, "sstc"),
            (1 << 12, "zba"),
            (1 << 13, "zbb"),
            (1 << 14, "zbc"),
            (1 << 15, "zbs"),
            (1 << 16, "zbkc"),
            (1 << 17, "zkt"),
            (1 << 18, "zicbom"),
            (1 << 19, "zicboz"),
            (1 << 20, "zihintpause"),
            (1 << 21, "svinval"),
            (1 << 22, "svnapot"),
            (1 << 23, "svpbmt"),
            (1 << 24, "sscofpmf"),
            (1 << 25, "smepmp"),
            (1 << 26, "xthead"),
            (1 << 27, "xthead-sync"),
        ];
        NAMES
            .iter()
            .filter(|(bit, _)| self.0 & bit != 0)
            .map(|(_, name)| *name)
            .collect()
    }
}

/// Immutable description of one CPU type.
#[derive(Clone, Copy, Debug)]
pub struct CpuProfile {
    pub name: &'static str,
    pub vendor: &'static str,
    /// Extensions the real CPU advertises.
    pub declared: IsaExtensions,
    /// Extensions this simulator fully implements for the profile.
    pub implemented: IsaExtensions,
    /// Extensions with an explicitly limited/partial implementation. These are
    /// not advertised in `dts_isa` and remain visible through `missing()`.
    pub partial: IsaExtensions,
    pub dts_isa: &'static str,
    pub dts_compatible: &'static [&'static str],
    pub mvendorid: u64,
    pub marchid: u64,
    pub mimpid: u64,
}

impl CpuProfile {
    /// Missing extensions that block using this profile to boot a guest.
    pub fn missing(&self) -> IsaExtensions {
        self.declared.difference(self.implemented)
    }

    /// Extensions that are declared but neither fully implemented nor
    /// explicitly accepted as partial.
    pub fn missing_required(&self) -> IsaExtensions {
        self.missing().difference(self.partial)
    }

    pub fn is_implemented(&self) -> bool {
        self.missing().is_empty()
    }

    pub fn misa(&self) -> u64 {
        self.implemented.union(self.partial).misa()
    }
}

const COMMON_IMPLEMENTED: IsaExtensions = IsaExtensions::I
    .union(IsaExtensions::M)
    .union(IsaExtensions::A)
    .union(IsaExtensions::S)
    .union(IsaExtensions::U)
    .union(IsaExtensions::ZICSR)
    .union(IsaExtensions::ZIFENCEI);

// Test fixture: exercises the paths where C is absent (C gating, misa).
// Kept available outside `cfg(test)` because the CPU crate's tests use it
// through the re-exported profile module.
const RHETSIM_IMA_IMPLEMENTED: IsaExtensions = COMMON_IMPLEMENTED.union(IsaExtensions::SSTC);

const RHETSIM_IMA_PROFILE: CpuProfile = CpuProfile {
    name: "rhetsim-rv64ima",
    vendor: "RhetSim",
    declared: RHETSIM_IMA_IMPLEMENTED,
    implemented: RHETSIM_IMA_IMPLEMENTED,
    partial: IsaExtensions::NONE,
    dts_isa: "rv64ima",
    dts_compatible: &["rhetsim,rv64ima"],
    mvendorid: 0,
    marchid: 0,
    mimpid: 0,
};

/// RhetSim's generic virtual CPU (`virt`). It contains every standard
/// extension the simulator implements and no vendor extensions, and is the
/// designated home for future standard extensions: add new bits here when they
/// are implemented. Smepmp stays out of `dts_isa`, matching the C908 profile.
const RHETSIM_VIRT_IMPLEMENTED: IsaExtensions = COMMON_IMPLEMENTED
    .union(IsaExtensions::C)
    .union(IsaExtensions::F)
    .union(IsaExtensions::D)
    .union(IsaExtensions::SSTC)
    .union(IsaExtensions::ZBA)
    .union(IsaExtensions::ZBB)
    .union(IsaExtensions::ZBC)
    .union(IsaExtensions::ZBS)
    .union(IsaExtensions::ZBKC)
    .union(IsaExtensions::ZKT)
    .union(IsaExtensions::ZICBOM)
    .union(IsaExtensions::ZICBOZ)
    .union(IsaExtensions::ZIHINTPAUSE)
    .union(IsaExtensions::SVINVAL)
    .union(IsaExtensions::SVNAPOT)
    .union(IsaExtensions::SVPBMT)
    .union(IsaExtensions::SSCOFPMF)
    .union(IsaExtensions::SMEPMP);

pub const VIRT_PROFILE: CpuProfile = CpuProfile {
    name: "virt",
    vendor: "RhetSim",
    declared: RHETSIM_VIRT_IMPLEMENTED,
    implemented: RHETSIM_VIRT_IMPLEMENTED,
    partial: IsaExtensions::NONE,
    dts_isa: "rv64imafdc_zicsr_zifencei_zba_zbb_zbc_zbs_zbkc_zkt_zicbom_zicboz_zihintpause_svinval_svnapot_svpbmt_sstc_sscofpmf",
    dts_compatible: &["rhetsim,virt"],
    mvendorid: 0,
    marchid: 0,
    mimpid: 0,
};

/// SiFive U74: RV64GC_Zba_Zbb_Sscofpmf, Sv39, M/S/U.
pub const U74_PROFILE: CpuProfile = CpuProfile {
    name: "u74",
    vendor: "SiFive",
    declared: IsaExtensions::I
        .union(IsaExtensions::M)
        .union(IsaExtensions::A)
        .union(IsaExtensions::F)
        .union(IsaExtensions::D)
        .union(IsaExtensions::C)
        .union(IsaExtensions::S)
        .union(IsaExtensions::U)
        .union(IsaExtensions::ZICSR)
        .union(IsaExtensions::ZIFENCEI)
        .union(IsaExtensions::ZBA)
        .union(IsaExtensions::ZBB)
        .union(IsaExtensions::SSCOFPMF),
    implemented: COMMON_IMPLEMENTED
        .union(IsaExtensions::C)
        .union(IsaExtensions::F)
        .union(IsaExtensions::D)
        .union(IsaExtensions::ZBA)
        .union(IsaExtensions::ZBB)
        .union(IsaExtensions::SSCOFPMF),
    partial: IsaExtensions::NONE,
    dts_isa: "rv64gc_zba_zbb_sscofpmf",
    dts_compatible: &["sifive,u74"],
    mvendorid: 0x489,
    marchid: 0,
    mimpid: 0,
};

const C908_IMPLEMENTED: IsaExtensions = COMMON_IMPLEMENTED
    .union(IsaExtensions::C)
    .union(IsaExtensions::F)
    .union(IsaExtensions::D)
    .union(IsaExtensions::ZBA)
    .union(IsaExtensions::ZBB)
    .union(IsaExtensions::ZBC)
    .union(IsaExtensions::ZBS)
    .union(IsaExtensions::ZBKC)
    .union(IsaExtensions::ZKT)
    .union(IsaExtensions::ZIHINTPAUSE)
    .union(IsaExtensions::ZICBOM)
    .union(IsaExtensions::ZICBOZ)
    .union(IsaExtensions::SVINVAL)
    .union(IsaExtensions::SVNAPOT)
    .union(IsaExtensions::SVPBMT)
    .union(IsaExtensions::SSTC)
    .union(IsaExtensions::SSCOFPMF)
    .union(IsaExtensions::XTHEAD_SYNC)
    .union(IsaExtensions::SMEPMP)
    .union(IsaExtensions::XTHEAD);

/// T-Head XuanTie C908 (aligned with QEMU `thead-c908`, without the optional
/// Vector unit): Smepmp plus the XThead vendor extensions.
pub const C908_PROFILE: CpuProfile = CpuProfile {
    name: "c908",
    vendor: "T-Head",
    declared: C908_IMPLEMENTED,
    implemented: C908_IMPLEMENTED,
    partial: IsaExtensions::NONE,
    dts_isa: "rv64imafdc_zicsr_zifencei_zba_zbb_zbc_zbs_zbkc_zkt_zicbom_zicboz_zihintpause_svinval_svnapot_svpbmt_sstc_sscofpmf_xtheadba_xtheadbb_xtheadbs_xtheadcmo_xtheadcondmov_xtheadfmemidx_xtheadfmv_xtheadmac_xtheadmemidx_xtheadmempair_xtheadsync",
    dts_compatible: &["thead,c908"],
    mvendorid: 0x5b7,
    marchid: 0x8d143000,
    mimpid: 0,
};

/// C908 with the 128-bit RVV 1.0 vector unit (the K230 big core, aligned with
/// QEMU `thead-c908v`).
///
/// Only a subset of the vector ISA is implemented today, so V is declared as
/// hardware capability and recorded in `partial`, not claimed in `implemented`
/// or `dts_isa`. The execution gate still accepts the partial subset and every
/// unsupported encoding traps illegal instead of aliasing another instruction.
const C908V_DECLARED: IsaExtensions = C908_IMPLEMENTED.union(IsaExtensions::V);

pub const C908V_PROFILE: CpuProfile = CpuProfile {
    name: "c908v",
    vendor: "T-Head",
    declared: C908V_DECLARED,
    implemented: C908_IMPLEMENTED,
    partial: IsaExtensions::V,
    dts_isa: "rv64imafdc_zicsr_zifencei_zba_zbb_zbc_zbs_zbkc_zkt_zicbom_zicboz_zihintpause_svinval_svnapot_svpbmt_sstc_sscofpmf_xtheadba_xtheadbb_xtheadbs_xtheadcmo_xtheadcondmov_xtheadfmemidx_xtheadfmv_xtheadmac_xtheadmemidx_xtheadmempair_xtheadsync",
    dts_compatible: &["thead,c908"],
    mvendorid: 0x5b7,
    marchid: 0x8d143000,
    mimpid: 0,
};

/// Supported CPU type selectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RiscvCpuType {
    /// RhetSim's generic virtual CPU with every implemented standard extension.
    #[default]
    Virt,
    /// SiFive U74 alignment profile.
    U74,
    /// T-Head C908 (QEMU `thead-c908` alignment; no Vector unit).
    C908,
    /// T-Head C908 with the 128-bit RVV 1.0 vector unit (QEMU `thead-c908v`).
    C908V,
    /// Test fixture without the C extension, used by gating tests.
    RhetSimRv64Ima,
}

impl RiscvCpuType {
    pub const ALL: &'static [Self] = &[Self::Virt, Self::U74, Self::C908, Self::C908V];

    pub fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if [
            "virt",
            "rhetsim-rv64-advanced",
            "rv64-advanced",
            "rhetsim-advanced",
            "advanced",
            "rhetsim-rv64imac",
            "rv64imac",
            "imac",
        ]
        .iter()
        .any(|alias| value.eq_ignore_ascii_case(alias))
        {
            Ok(Self::Virt)
        } else if ["u74", "sifive-u74"]
            .iter()
            .any(|alias| value.eq_ignore_ascii_case(alias))
        {
            Ok(Self::U74)
        } else if [
            "c908",
            "thead-c908",
            "thead-c908-full",
            "c908-full",
            "xuantie-c908",
        ]
        .iter()
        .any(|alias| value.eq_ignore_ascii_case(alias))
        {
            Ok(Self::C908)
        } else if ["c908v", "thead-c908v", "thead-c908-v", "c908-v"]
            .iter()
            .any(|alias| value.eq_ignore_ascii_case(alias))
        {
            Ok(Self::C908V)
        } else {
            Err(format!(
                "unknown RISC-V CPU type '{value}' (known: {})",
                Self::ALL
                    .iter()
                    .map(|t| t.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }

    pub const fn profile(self) -> &'static CpuProfile {
        match self {
            Self::Virt => &VIRT_PROFILE,
            Self::U74 => &U74_PROFILE,
            Self::C908 => &C908_PROFILE,
            Self::C908V => &C908V_PROFILE,
            Self::RhetSimRv64Ima => &RHETSIM_IMA_PROFILE,
        }
    }

    pub const fn name(self) -> &'static str {
        self.profile().name
    }

    /// Accepted selector aliases for this profile.
    pub const fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Virt => &[
                "rv64imac",
                "imac",
                "rhetsim-rv64imac",
                "rv64-advanced",
                "rhetsim-advanced",
                "advanced",
                "rhetsim-rv64-advanced",
            ],
            Self::U74 => &["sifive-u74"],
            Self::C908 => &["thead-c908", "thead-c908-full", "c908-full", "xuantie-c908"],
            Self::C908V => &["c908-v", "thead-c908-v", "thead-c908v"],
            Self::RhetSimRv64Ima => &["rv64ima"],
        }
    }

    /// Serializable tooling descriptor for this profile.
    pub fn descriptor(self) -> ProfileDescriptor {
        let profile = self.profile();
        ProfileDescriptor::new(
            profile.name,
            self.aliases(),
            format!("{} — {}", profile.vendor, profile.dts_isa),
        )
    }

    pub fn has_compressed(self) -> bool {
        self.profile().implemented.contains(IsaExtensions::C)
    }

    /// True when the profile implements the vector extension.
    pub fn has_vector(self) -> bool {
        let profile = self.profile();
        profile.implemented.contains(IsaExtensions::V) || profile.partial.contains(IsaExtensions::V)
    }

    /// True when the profile implements single-precision floating point (F).
    pub fn has_fp(self) -> bool {
        self.profile().implemented.contains(IsaExtensions::F)
    }

    /// True when the profile implements double-precision floating point (D).
    pub fn has_double(self) -> bool {
        self.profile().implemented.contains(IsaExtensions::D)
    }

    /// True when the profile implements T-Head XThead vendor instructions.
    pub fn has_xthead(self) -> bool {
        self.profile().implemented.contains(IsaExtensions::XTHEAD)
    }

    /// True when the profile implements the XTheadSync barrier.
    pub fn has_xthead_sync(self) -> bool {
        self.profile()
            .implemented
            .contains(IsaExtensions::XTHEAD_SYNC)
    }

    /// True when the profile implements Zicbom cache-block management.
    pub fn has_zicbom(self) -> bool {
        self.profile().implemented.contains(IsaExtensions::ZICBOM)
    }

    /// True when the profile implements Zicboz cache-block zeroing.
    pub fn has_zicboz(self) -> bool {
        self.profile().implemented.contains(IsaExtensions::ZICBOZ)
    }

    pub fn misa(self) -> u64 {
        self.profile().misa()
    }

    /// Reject a profile whose declared extensions are neither implemented
    /// nor explicitly accepted as partial.
    pub fn ensure_implemented(self) -> Result<(), String> {
        let missing = self.profile().missing_required();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "CPU type '{}' declares unimplemented extensions: {}",
                self.name(),
                missing.names().join(", ")
            ))
        }
    }
}

/// One semantic RISC-V CPU profile owned by the CPU component.
///
/// Unlike [`ProfileDescriptor`] (which is display-only metadata in the kit),
/// this entry carries the attributes needed by configuration validation and
/// system description generation. Built-in profiles mirror [`RiscvCpuType`];
/// a test catalog can add a same-ISA profile without changing platform code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiscvCpuProfile {
    /// Canonical profile name.
    pub name: String,
    /// Accepted selector aliases.
    pub aliases: Vec<String>,
    /// Profile vendor.
    pub vendor: String,
    /// Extensions the real CPU advertises.
    pub declared: IsaExtensions,
    /// Extensions this simulator implements for the profile.
    pub implemented: IsaExtensions,
    /// Extensions with an explicitly partial implementation.
    pub partial: IsaExtensions,
    /// Device-tree `riscv,isa` string.
    pub dts_isa: String,
    /// Device-tree compatible strings.
    pub dts_compatible: Vec<String>,
    /// `mvendorid` value.
    pub mvendorid: u64,
    /// `marchid` value.
    pub marchid: u64,
    /// `mimpid` value.
    pub mimpid: u64,
    /// Runtime ISA execution baseline used by this CPU component.
    pub execution: RiscvCpuType,
    /// One-line tooling summary.
    pub summary: String,
}

impl RiscvCpuProfile {
    /// Build a semantic profile entry for an existing execution baseline.
    pub fn new(
        name: impl Into<String>,
        dts_isa: impl Into<String>,
        execution: RiscvCpuType,
        implemented: IsaExtensions,
    ) -> Self {
        let name = name.into();
        let dts_isa = dts_isa.into();
        Self {
            name,
            aliases: Vec::new(),
            vendor: "RhetSim".to_string(),
            declared: implemented,
            implemented,
            partial: IsaExtensions::NONE,
            summary: format!("RhetSim — {dts_isa}"),
            dts_isa,
            dts_compatible: Vec::new(),
            mvendorid: 0,
            marchid: 0,
            mimpid: 0,
            execution,
        }
    }

    /// Convert a built-in execution profile into a semantic table entry.
    pub fn from_cpu_type(cpu_type: RiscvCpuType) -> Self {
        let profile = cpu_type.profile();
        let descriptor = cpu_type.descriptor();
        Self {
            name: profile.name.to_string(),
            aliases: cpu_type
                .aliases()
                .iter()
                .map(|alias| (*alias).to_string())
                .collect(),
            vendor: profile.vendor.to_string(),
            declared: profile.declared,
            implemented: profile.implemented,
            partial: profile.partial,
            dts_isa: profile.dts_isa.to_string(),
            dts_compatible: profile
                .dts_compatible
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            mvendorid: profile.mvendorid,
            marchid: profile.marchid,
            mimpid: profile.mimpid,
            execution: cpu_type,
            summary: descriptor.summary,
        }
    }

    /// Set accepted selector aliases.
    pub fn with_aliases(mut self, aliases: &[&str]) -> Self {
        self.aliases = aliases.iter().map(|alias| (*alias).to_string()).collect();
        self
    }

    /// Set the profile vendor.
    pub fn with_vendor(mut self, vendor: impl Into<String>) -> Self {
        self.vendor = vendor.into();
        self
    }

    /// Set the tooling summary.
    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = summary.into();
        self
    }

    /// Serializable display descriptor generated from this semantic entry.
    pub fn descriptor(&self) -> ProfileDescriptor {
        let aliases: Vec<&str> = self.aliases.iter().map(String::as_str).collect();
        ProfileDescriptor::new(self.name.clone(), &aliases, self.summary.clone())
    }

    /// Extensions declared but not fully implemented by this profile.
    pub fn missing(&self) -> IsaExtensions {
        self.declared.difference(self.implemented)
    }

    /// Reject a profile whose declared extensions are neither implemented
    /// nor explicitly accepted as partial.
    pub fn ensure_implemented(&self) -> Result<(), String> {
        let missing = self.missing().difference(self.partial);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "CPU type '{}' declares unimplemented extensions: {}",
                self.name,
                missing.names().join(", ")
            ))
        }
    }

    /// `misa` value for this profile.
    pub fn misa(&self) -> u64 {
        self.implemented.union(self.partial).misa()
    }
}

/// Component-owned table of semantic RISC-V CPU profiles.
#[derive(Clone, Debug)]
pub struct RiscvProfileTable {
    profiles: Vec<RiscvCpuProfile>,
}

impl RiscvProfileTable {
    /// Built-in public profiles in canonical [`RiscvCpuType::ALL`] order.
    pub fn builtin() -> Self {
        Self {
            profiles: RiscvCpuType::ALL
                .iter()
                .map(|cpu_type| RiscvCpuProfile::from_cpu_type(*cpu_type))
                .collect(),
        }
    }

    /// Build a table from explicit entries.
    pub fn from_profiles(profiles: Vec<RiscvCpuProfile>) -> Self {
        Self { profiles }
    }

    /// All entries in registration order.
    pub fn profiles(&self) -> &[RiscvCpuProfile] {
        &self.profiles
    }

    /// Register another profile entry.
    pub fn push(&mut self, profile: RiscvCpuProfile) {
        self.profiles.push(profile);
    }

    /// Builder-style registration of another profile entry.
    pub fn with_profile(mut self, profile: RiscvCpuProfile) -> Self {
        self.push(profile);
        self
    }

    /// Display descriptors for all registered profiles.
    pub fn descriptors(&self) -> Vec<ProfileDescriptor> {
        self.profiles
            .iter()
            .map(RiscvCpuProfile::descriptor)
            .collect()
    }

    /// Resolve one selector by canonical name or alias.
    pub fn resolve(&self, selector: &str) -> Result<&RiscvCpuProfile, String> {
        let selector = selector.trim();
        self.profiles
            .iter()
            .find(|profile| {
                profile.name.eq_ignore_ascii_case(selector)
                    || profile
                        .aliases
                        .iter()
                        .any(|alias| alias.eq_ignore_ascii_case(selector))
            })
            .ok_or_else(|| {
                format!(
                    "unknown RISC-V CPU type '{selector}' (known: {})",
                    self.profiles
                        .iter()
                        .map(|profile| profile.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
    }

    /// Resolve an optional selector, falling back to the default profile.
    pub fn resolve_optional(&self, selector: Option<&str>) -> Result<&RiscvCpuProfile, String> {
        match selector {
            Some(value) if !value.trim().is_empty() => self.resolve(value),
            _ => self.resolve(RiscvCpuType::default().name()),
        }
    }
}

/// Tooling descriptors for every public RISC-V profile.
pub fn profile_descriptors() -> Vec<ProfileDescriptor> {
    RiscvProfileTable::builtin().descriptors()
}
