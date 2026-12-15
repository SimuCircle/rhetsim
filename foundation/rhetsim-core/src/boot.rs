//! Declarative domain boot and memory configuration.
//!
//! These types are shared between manifest parsing, the realizer (which injects
//! the owning domain's boot description into component build contexts) and
//! architecture machine cores.

use crate::unit::BootStep;

/// One boot asset a [`BootDesc`] can declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootAssetKind {
    /// Boot firmware (for example OpenSBI).
    Firmware,
    /// Kernel image.
    Kernel,
    /// Initial ramdisk.
    Initrd,
    /// Device tree blob.
    Dtb,
}

impl BootAssetKind {
    /// Stable manifest/CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::Kernel => "kernel",
            Self::Initrd => "initrd",
            Self::Dtb => "dtb",
        }
    }
}

/// Borrowed declaration of one boot asset.
#[derive(Debug, Clone, Copy)]
pub struct BootAssetRef<'a> {
    /// Asset kind.
    pub kind: BootAssetKind,
    /// Declared path, if any.
    pub path: Option<&'a str>,
    /// Declared load address, if any.
    pub addr: Option<u64>,
}

/// Execution route declared by a document's boot configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum BootRoute {
    /// Firmware/CPU boot loop (OpenSBI + Linux, bare-metal firmware).
    Firmware,
    /// Realized platform scheduler loop.
    Platform,
}

/// Declarative guest memory region owned by a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct MemoryDesc {
    /// Guest-physical base address (defaults to zero).
    #[cfg_attr(feature = "serde", serde(default))]
    pub base: u64,
    /// Region size in bytes.
    pub size: u64,
}

/// Declarative boot and memory description for one domain.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct BootDesc {
    /// Explicit boot route; when omitted, presence of firmware selects the
    /// firmware route.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub route: Option<BootRoute>,
    /// Firmware image path.
    #[cfg_attr(feature = "serde", serde(default))]
    pub firmware: Option<String>,
    /// Firmware load address.
    #[cfg_attr(feature = "serde", serde(default))]
    pub firmware_addr: Option<u64>,
    /// Kernel/payload image path.
    #[cfg_attr(feature = "serde", serde(default))]
    pub kernel: Option<String>,
    /// Kernel load address.
    #[cfg_attr(feature = "serde", serde(default))]
    pub kernel_addr: Option<u64>,
    /// Initial ramdisk path.
    #[cfg_attr(feature = "serde", serde(default))]
    pub initrd: Option<String>,
    /// Initial ramdisk load address.
    #[cfg_attr(feature = "serde", serde(default))]
    pub initrd_addr: Option<u64>,
    /// Device tree blob path.
    #[cfg_attr(feature = "serde", serde(default))]
    pub dtb: Option<String>,
    /// Device tree blob load address.
    #[cfg_attr(feature = "serde", serde(default))]
    pub dtb_addr: Option<u64>,
    /// Kernel command line / boot arguments.
    #[cfg_attr(feature = "serde", serde(default, alias = "cmdline"))]
    pub append: Option<String>,
    /// Startup mode for flat x86 payloads (`real16`, `protected32`, `long64`).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub mode: Option<String>,
    /// Flat payload load address.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub load_addr: Option<u64>,
    /// Flat payload entry address.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub entry: Option<u64>,
    /// Flat payload initial stack pointer.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub stack: Option<u64>,
    /// Declared guest memory region for the domain.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub memory: Option<MemoryDesc>,
    /// Install ACPI tables for bzImage boots (defaults to true).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub acpi: Option<bool>,
    /// Mirror the COM1 console to stdout (defaults to true).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub console: Option<bool>,
    /// KVM exit guard (0 disables it).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub max_exits: Option<u64>,
    /// Declarative boot sequence steps.
    #[cfg_attr(feature = "serde", serde(default))]
    pub sequence: Vec<BootStep>,
}

impl BootDesc {
    /// Whether no asset, address, append string, boot option or sequence is
    /// declared.
    pub fn is_empty(&self) -> bool {
        self.route.is_none()
            && self.firmware.is_none()
            && self.firmware_addr.is_none()
            && self.kernel.is_none()
            && self.kernel_addr.is_none()
            && self.initrd.is_none()
            && self.initrd_addr.is_none()
            && self.dtb.is_none()
            && self.dtb_addr.is_none()
            && self.append.is_none()
            && self.mode.is_none()
            && self.load_addr.is_none()
            && self.entry.is_none()
            && self.stack.is_none()
            && self.memory.is_none()
            && self.acpi.is_none()
            && self.console.is_none()
            && self.max_exits.is_none()
            && self.sequence.is_empty()
    }

    /// Declared assets in firmware/kernel/initrd/dtb order.
    pub fn assets(&self) -> [BootAssetRef<'_>; 4] {
        [
            BootAssetRef {
                kind: BootAssetKind::Firmware,
                path: self.firmware.as_deref(),
                addr: self.firmware_addr,
            },
            BootAssetRef {
                kind: BootAssetKind::Kernel,
                path: self.kernel.as_deref(),
                addr: self.kernel_addr,
            },
            BootAssetRef {
                kind: BootAssetKind::Initrd,
                path: self.initrd.as_deref(),
                addr: self.initrd_addr,
            },
            BootAssetRef {
                kind: BootAssetKind::Dtb,
                path: self.dtb.as_deref(),
                addr: self.dtb_addr,
            },
        ]
    }
}
