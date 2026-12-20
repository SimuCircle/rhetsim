//! Compile-time embedded reference platform and device-project layers.
//!
//! These are the same TOML files that live under `platforms/cpu` and
//! `platforms/device`. Layer references in machine/board files may name one of
//! these entries by logical name instead of a filesystem path, so external
//! configurations (for example dev-platform instances) stay pure composition.

/// One embedded CPU platform. The board and SoC layers are kept separately
/// because board references select the pair while SoC references select only
/// the chip layer.
pub struct EmbeddedPlatform {
    /// Canonical platform/machine name.
    pub name: &'static str,
    /// Additional logical names accepted by layer references.
    pub aliases: &'static [&'static str],
    /// Architecture associated with this platform.
    pub arch: &'static str,
    /// Embedded board layer name (`name = ...` in board.toml).
    pub board_name: &'static str,
    /// Embedded SoC layer name (`name = ...` in soc/*.toml).
    pub soc_name: &'static str,
    pub machine: &'static str,
    pub board: &'static str,
    pub soc: &'static str,
    pub profile: Option<&'static str>,
}

/// One embedded device project (board + device SoC).
pub struct EmbeddedDevice {
    /// Canonical device project name (usually the project directory/SoC name).
    pub name: &'static str,
    /// Additional logical names accepted by device references.
    pub aliases: &'static [&'static str],
    pub board_name: &'static str,
    pub soc_name: &'static str,
    pub board: &'static str,
    pub soc: &'static str,
}

pub const EMBEDDED_PLATFORMS: &[EmbeddedPlatform] = &[
    EmbeddedPlatform {
        name: "riscv-virt",
        aliases: &["virt", "riscv-virt-board"],
        arch: "riscv64",
        board_name: "riscv-virt-board",
        soc_name: "riscv-virt-soc",
        machine: include_str!("../../../../platforms/cpu/embedded/riscv-virt/machine.toml"),
        board: include_str!("../../../../platforms/cpu/embedded/riscv-virt/board.toml"),
        soc: include_str!("../../../../platforms/cpu/embedded/riscv-virt/soc/riscv-virt.toml"),
        profile: None,
    },
    EmbeddedPlatform {
        name: "riscv-virt-advanced",
        aliases: &["advanced", "riscv-virt-advanced-board"],
        arch: "riscv64",
        board_name: "riscv-virt-advanced-board",
        soc_name: "rhetsim-advanced-soc",
        machine: include_str!("../../../../platforms/cpu/server/riscv-virt-advanced/machine.toml"),
        board: include_str!("../../../../platforms/cpu/server/riscv-virt-advanced/board.toml"),
        soc: include_str!(
            "../../../../platforms/cpu/server/riscv-virt-advanced/soc/riscv-virt-advanced.toml"
        ),
        profile: None,
    },
    EmbeddedPlatform {
        name: "canmv-k230",
        aliases: &["k230"],
        arch: "riscv64",
        board_name: "canmv-k230",
        soc_name: "k230",
        machine: include_str!("../../../../platforms/cpu/embedded/canmv-k230/machine.toml"),
        board: include_str!("../../../../platforms/cpu/embedded/canmv-k230/board.toml"),
        soc: include_str!("../../../../platforms/cpu/embedded/canmv-k230/soc/k230.toml"),
        profile: Some(include_str!(
            "../../../../platforms/cpu/embedded/canmv-k230/profile.toml"
        )),
    },
    EmbeddedPlatform {
        name: "visionfive2",
        aliases: &["visionfive2-board"],
        arch: "riscv64",
        board_name: "visionfive2-board",
        soc_name: "visionfive2-soc",
        machine: include_str!("../../../../platforms/cpu/embedded/visionfive2/machine.toml"),
        board: include_str!("../../../../platforms/cpu/embedded/visionfive2/board.toml"),
        soc: include_str!("../../../../platforms/cpu/embedded/visionfive2/soc/u74.toml"),
        profile: None,
    },
    EmbeddedPlatform {
        name: "c908",
        aliases: &["c908-board"],
        arch: "riscv64",
        board_name: "c908-board",
        soc_name: "c908-soc",
        machine: include_str!("../../../../platforms/cpu/embedded/c908/machine.toml"),
        board: include_str!("../../../../platforms/cpu/embedded/c908/board.toml"),
        soc: include_str!("../../../../platforms/cpu/embedded/c908/soc/c908.toml"),
        profile: None,
    },
    EmbeddedPlatform {
        name: "x86-kvm",
        aliases: &["x86", "x86-kvm-board"],
        arch: "x86_64",
        board_name: "x86-kvm-board",
        soc_name: "x86-kvm-soc",
        machine: include_str!("../../../../platforms/cpu/server/x86-kvm/machine.toml"),
        board: include_str!("../../../../platforms/cpu/server/x86-kvm/board.toml"),
        soc: include_str!("../../../../platforms/cpu/server/x86-kvm/soc/x86-kvm.toml"),
        profile: None,
    },
];

pub const EMBEDDED_DEVICES: &[EmbeddedDevice] = &[
    EmbeddedDevice {
        name: "sapphire",
        aliases: &["sapphire-board"],
        board_name: "sapphire-board",
        soc_name: "sapphire",
        board: include_str!("../../../../platforms/device/dpu/sapphire/board.toml"),
        soc: include_str!("../../../../platforms/device/dpu/sapphire/soc/sapphire.toml"),
    },
    EmbeddedDevice {
        name: "hetero",
        aliases: &["hetero-board"],
        board_name: "hetero-board",
        soc_name: "hetero",
        board: include_str!("../../../../platforms/device/gpgpu/hetero/board.toml"),
        soc: include_str!("../../../../platforms/device/gpgpu/hetero/soc/hetero.toml"),
    },
];

/// Find an embedded CPU platform by logical name, alias, board name or SoC
/// name. Exact matches on the canonical name take precedence.
pub fn find_platform(name: &str) -> Option<&'static EmbeddedPlatform> {
    EMBEDDED_PLATFORMS.iter().find(|platform| {
        platform.name == name
            || platform.aliases.contains(&name)
            || platform.board_name == name
            || platform.soc_name == name
    })
}

/// Find an embedded CPU platform by SoC layer name only.
pub fn find_platform_soc(name: &str) -> Option<&'static EmbeddedPlatform> {
    EMBEDDED_PLATFORMS.iter().find(|platform| {
        platform.soc_name == name || platform.name == name || platform.aliases.contains(&name)
    })
}

/// Find an embedded device project by logical name, alias, board name or SoC
/// name.
pub fn find_device(name: &str) -> Option<&'static EmbeddedDevice> {
    EMBEDDED_DEVICES.iter().find(|device| {
        device.name == name
            || device.aliases.contains(&name)
            || device.board_name == name
            || device.soc_name == name
    })
}

/// Normalize a user-facing architecture name to its canonical spelling.
pub fn normalize_arch(arch: &str) -> Option<&'static str> {
    match arch.trim().to_ascii_lowercase().as_str() {
        "riscv64" | "rv64" | "riscv" | "riscv64gc" => Some("riscv64"),
        "x86_64" | "x86-64" | "x86" | "amd64" => Some("x86_64"),
        _ => None,
    }
}

/// Default embedded CPU platform for an architecture.
pub fn default_platform_for_arch(arch: &str) -> Option<&'static EmbeddedPlatform> {
    let arch = normalize_arch(arch)?;
    match arch {
        "riscv64" => find_platform("riscv-virt"),
        "x86_64" => find_platform("x86-kvm"),
        _ => None,
    }
}

/// Architecture of an embedded platform name.
pub fn platform_arch(name: &str) -> Option<&'static str> {
    find_platform(name).map(|platform| platform.arch)
}

/// Supported canonical architecture names.
pub fn supported_arches() -> &'static [&'static str] {
    &["riscv64", "x86_64"]
}

/// Logical names accepted for embedded platforms.
pub fn platform_names() -> Vec<&'static str> {
    let mut names = Vec::new();
    for platform in EMBEDDED_PLATFORMS {
        names.push(platform.name);
        names.extend(platform.aliases.iter().copied());
    }
    names
}

/// Logical names accepted for embedded devices.
pub fn device_names() -> Vec<&'static str> {
    let mut names = Vec::new();
    for device in EMBEDDED_DEVICES {
        names.push(device.name);
        names.extend(device.aliases.iter().copied());
    }
    names
}
