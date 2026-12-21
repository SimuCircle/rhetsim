//! Common boot asset loading and materialization.
//!
//! The platform resolves manifest-relative paths, reads each declared asset
//! once, records its SHA-256 digest and hands the bytes to the architecture
//! boot protocol. Components never read boot files themselves; the
//! deterministic path materializes assets into a domain memory bus through
//! [`write_asset_to_bus`].

use rhetsim_core::boot::{AssetKind, BootContext, LoadedBootAsset};
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::digest::sha256;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::security::SecurityWorld;
use rhetsim_fdt::{ChosenPatch, Fdt};
use rhetsim_manifest::boot_plan::{
    DEFAULT_DTB_OFFSET, DEFAULT_FIRMWARE_OFFSET, DEFAULT_INITRD_OFFSET, DEFAULT_KERNEL_OFFSET,
};
use rhetsim_manifest::manifest::BootDesc;
use std::path::Path;

/// Default DRAM-relative offset of one asset kind; extra kinds default to
/// offset zero.
pub fn default_offset(kind: &AssetKind) -> u64 {
    if kind.name() == AssetKind::FIRMWARE {
        DEFAULT_FIRMWARE_OFFSET
    } else if kind.name() == AssetKind::KERNEL {
        DEFAULT_KERNEL_OFFSET
    } else if kind.name() == AssetKind::INITRD {
        DEFAULT_INITRD_OFFSET
    } else if kind.name() == AssetKind::DTB {
        DEFAULT_DTB_OFFSET
    } else {
        0
    }
}

/// Resolve a manifest-relative asset path.
pub fn resolve_asset_path(manifest_dir: &Path, path: &str) -> std::path::PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        manifest_dir.join(candidate)
    }
}

/// Load every declared asset of a boot description into a [`BootContext`].
///
/// `dram_base` supplies the default load address for assets without an
/// explicit address. Missing files are hard errors; every loaded asset
/// carries its SHA-256 digest for evidence. Optional DTB and initrd addresses
/// without a path are load hints (for generated or CLI-supplied assets) and
/// are ignored when the asset is not loaded.
pub fn load_boot_context(
    boot: &BootDesc,
    manifest_dir: &Path,
    dram_base: u64,
) -> RhetResult<BootContext> {
    let mut assets = Vec::new();
    for asset in boot.assets() {
        let Some(path) = asset.path.filter(|path| !path.is_empty()) else {
            if asset.addr.is_some() {
                // DTB/initrd addresses may be hints: the DTB can be generated
                // by the platform and an initrd may be omitted for disk-root
                // boots even when the manifest reserves its load address.
                let name = asset.kind.name();
                if name == AssetKind::DTB || name == AssetKind::INITRD {
                    continue;
                }
                return Err(RhetError::InvalidConfig(format!(
                    "{name} load address declared without a path"
                )));
            }
            continue;
        };
        let resolved = resolve_asset_path(manifest_dir, path);
        let data = std::fs::read(&resolved).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "read {} asset '{}': {error}",
                asset.kind.name(),
                resolved.display()
            ))
        })?;
        let addr = asset
            .addr
            .unwrap_or_else(|| dram_base.saturating_add(default_offset(&asset.kind)));
        assets.push(LoadedBootAsset {
            kind: asset.kind,
            path: resolved,
            addr,
            digest: sha256(&data),
            data,
        });
    }
    Ok(BootContext {
        desc: boot.clone(),
        assets,
    })
}

/// Materialize one asset into a domain memory bus at its load address.
///
/// Asset loading is a platform action and runs as Root, so it can populate
/// Secure/Realm mappings the guest itself could not touch.
pub fn write_asset_to_bus(bus: &MemBus, asset: &LoadedBootAsset) -> RhetResult<()> {
    bus.write_bytes(asset.addr, &asset.data, 0, SecurityWorld::Root)
}

/// Patch the DTB `/chosen` node with the kernel command line and the initrd
/// address/size region. Machine-specific node patching stays with the boot
/// path; this is the shared chosen-args step.
pub fn patch_chosen(
    data: &[u8],
    bootargs: Option<&str>,
    initrd: Option<(u64, u64)>,
) -> Result<Vec<u8>, String> {
    let mut fdt = Fdt::parse(data).map_err(|error| error.to_string())?;
    fdt.patch_chosen(&ChosenPatch {
        bootargs: bootargs.map(str::to_string),
        initrd,
    })
    .map_err(|error| error.to_string())?;
    fdt.to_bytes().map_err(|error| error.to_string())
}

/// Read the DTB `/cpus/timebase-frequency`, if the tree declares one.
pub fn timebase_from_dtb(data: &[u8]) -> Option<u64> {
    Fdt::parse(data)
        .ok()
        .and_then(|fdt| {
            fdt.find("/cpus")
                .and_then(|cpus| cpus.cells("timebase-frequency"))
                .and_then(|cells| cells.first().copied())
        })
        .filter(|hz| *hz != 0)
        .map(u64::from)
}
