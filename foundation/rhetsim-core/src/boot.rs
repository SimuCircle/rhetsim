//! Declarative domain boot and memory configuration.
//!
//! These types are shared between manifest parsing, the realizer (which injects
//! the owning domain's boot description into component build contexts) and
//! architecture machine cores.

use crate::error::RhetResult;
use crate::unit::BootStep;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// One boot asset kind.
///
/// The four standard kinds are exposed as constants; the type is open so
/// components may declare additional named assets (`[boot.extra_assets]`)
/// without changing the core enum.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct AssetKind(pub String);

impl AssetKind {
    /// Boot firmware (for example OpenSBI).
    pub const FIRMWARE: &'static str = "firmware";
    /// Kernel image.
    pub const KERNEL: &'static str = "kernel";
    /// Initial ramdisk.
    pub const INITRD: &'static str = "initrd";
    /// Device tree blob.
    pub const DTB: &'static str = "dtb";

    /// Build an asset kind from its manifest/CLI name.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Stable manifest/CLI name.
    pub fn name(&self) -> &str {
        &self.0
    }
}

/// One extra (non-standard) boot asset declared under `[boot.extra_assets]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct ExtraAssetDesc {
    /// Asset path.
    #[cfg_attr(feature = "serde", serde(default))]
    pub path: Option<String>,
    /// Explicit load address.
    #[cfg_attr(feature = "serde", serde(default))]
    pub addr: Option<u64>,
}

/// One boot asset after path resolution and loading.
///
/// The platform loads assets once, records their digest and hands the bytes
/// to the architecture boot protocol; components never perform file I/O on
/// boot assets themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedBootAsset {
    /// Asset kind.
    pub kind: AssetKind,
    /// Resolved path the bytes were read from.
    pub path: PathBuf,
    /// Effective load address (explicit or DRAM-relative default).
    pub addr: u64,
    /// Raw asset bytes.
    pub data: Vec<u8>,
    /// SHA-256 digest of the asset bytes.
    pub digest: [u8; 32],
}

/// Effective boot description plus every loaded asset for one domain.
///
/// Built by the platform/realizer from a [`BootDesc`]; carried into component
/// build contexts so architecture machine cores consume resolved bytes
/// instead of reading files.
#[derive(Debug, Clone, Default)]
pub struct BootContext {
    /// Declarative boot description of the domain.
    pub desc: BootDesc,
    /// Loaded assets in firmware/kernel/initrd/dtb declaration order,
    /// followed by extra named assets.
    pub assets: Vec<LoadedBootAsset>,
}

impl BootContext {
    /// Find the loaded asset of one kind.
    pub fn asset(&self, kind: &str) -> Option<&LoadedBootAsset> {
        self.assets.iter().find(|asset| asset.kind.name() == kind)
    }
}

/// Architecture boot protocol implemented by machine-core components.
///
/// The platform loads every declared asset once (see [`BootContext`]) and
/// calls [`BootProtocol::prepare_boot`] before realization; the protocol owns
/// image-format parsing, validation and the architecture handoff (RISC-V
/// OpenSBI/Linux, x86 bzImage/flat/firmware reset).
pub trait BootProtocol: Send {
    /// Validate `ctx` against this architecture and prepare the machine core.
    fn prepare_boot(&mut self, ctx: &BootContext) -> RhetResult<()>;

    /// Load an auxiliary boot image (for example a secondary-core firmware)
    /// into the machine memory at `addr`, returning its entry address.
    ///
    /// Protocols that do not support auxiliary images return
    /// [`RhetError::NotSupported`](crate::error::RhetError::NotSupported).
    fn load_aux_image(&mut self, _data: &[u8], _addr: u64) -> RhetResult<u64> {
        Err(crate::error::RhetError::NotSupported(
            "boot protocol does not support auxiliary images",
        ))
    }
}

/// Host-side control handle for executable machine-core tuning.
///
/// The platform uses this generic contract for execution knobs that vary by
/// implementation: JIT mode, direct host-memory mapping and heterogeneous /
/// local-view boot handoff. Components that do not use a knob keep the
/// default no-op implementation.
pub trait MachineCoreControl: Send {
    /// Enable or disable the machine core's JIT engine.
    fn set_jit_enabled(&mut self, _enabled: bool) {}

    /// Set the JIT tiering threshold (1 compiles on first execution).
    fn set_jit_hot_threshold(&mut self, _threshold: u32) {}

    /// Provide a direct host pointer to guest memory for fast paths.
    fn set_direct_memory(&mut self, _ptr: *mut u8, _base: u64, _size: u64) {}

    /// Configure the boot entry for this hart after optional auxiliary-image
    /// loading and local-core-view selection.
    ///
    /// `hart_index` is the unit's index in the domain's executable order;
    /// `aux_entry` is the secondary-core entry returned by
    /// [`BootProtocol::load_aux_image`], when an auxiliary image was loaded.
    fn configure_boot_handoff(
        &mut self,
        _hart_index: usize,
        _aux_entry: Option<u64>,
        _local_core_view: bool,
    ) -> RhetResult<()> {
        Ok(())
    }

    /// Current entry PC, when the core exposes one for diagnostics.
    fn entry_pc(&self) -> Option<u64> {
        None
    }
}

/// Borrowed declaration of one boot asset.
#[derive(Debug, Clone)]
pub struct BootAssetRef<'a> {
    /// Asset kind.
    pub kind: AssetKind,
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
    /// Extra named assets beyond the four standard kinds.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "BTreeMap::is_empty")
    )]
    pub extra_assets: BTreeMap<String, ExtraAssetDesc>,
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
            && self.extra_assets.is_empty()
    }

    /// Declared assets in firmware/kernel/initrd/dtb order, followed by
    /// extra named assets in name order.
    pub fn assets(&self) -> Vec<BootAssetRef<'_>> {
        let mut assets = vec![
            BootAssetRef {
                kind: AssetKind::new(AssetKind::FIRMWARE),
                path: self.firmware.as_deref(),
                addr: self.firmware_addr,
            },
            BootAssetRef {
                kind: AssetKind::new(AssetKind::KERNEL),
                path: self.kernel.as_deref(),
                addr: self.kernel_addr,
            },
            BootAssetRef {
                kind: AssetKind::new(AssetKind::INITRD),
                path: self.initrd.as_deref(),
                addr: self.initrd_addr,
            },
            BootAssetRef {
                kind: AssetKind::new(AssetKind::DTB),
                path: self.dtb.as_deref(),
                addr: self.dtb_addr,
            },
        ];
        assets.extend(self.extra_assets.iter().map(|(name, extra)| BootAssetRef {
            kind: AssetKind::new(name.as_str()),
            path: extra.path.as_deref(),
            addr: extra.addr,
        }));
        assets
    }
}
