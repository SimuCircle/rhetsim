//! Boot asset resolution: firmware, kernel, initrd, DTB and timebase.

use crate::cli::args::ParsedArgs;
use crate::*;
use rhetsim_manifest::BootDesc;
use rhetsim_realizer::{load_boot_context, timebase_from_dtb};
use std::path::Path;

/// Raw boot assets read once before the reboot loop.
pub(crate) struct BootAssets {
    pub(crate) firmware: Vec<u8>,
    pub(crate) kernel: Vec<u8>,
    pub(crate) dtb: Vec<u8>,
    pub(crate) initrd: Option<Vec<u8>>,
    pub(crate) timebase_hz: u64,
}

/// Effective boot description with CLI overrides applied and every path
/// resolved (CLI values are current-directory relative, manifest values are
/// manifest-directory relative).
fn effective_boot(
    boot: &BootDesc,
    parsed: &ParsedArgs,
    manifest_dir: &Path,
) -> Result<BootDesc, cli::CliError> {
    let mut boot = boot.clone();
    for (flag, slot) in [
        ("--firmware", &mut boot.firmware),
        ("--kernel", &mut boot.kernel),
        ("--initrd", &mut boot.initrd),
        ("--dtb", &mut boot.dtb),
    ] {
        if let Some(cli_val) = parsed.str(flag) {
            // CLI values are current-directory relative; make them absolute
            // so the common loader's manifest-relative resolution is bypassed.
            *slot = Some(
                std::path::absolute(&cli_val)
                    .map_err(|error| cli::CliError::runtime(format!("resolve {flag}: {error}")))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if let Some(name) = slot.as_ref() {
            *slot = Some(manifest_dir.join(name).to_string_lossy().into_owned());
        }
    }
    Ok(boot)
}

pub(crate) fn load_boot_assets(
    boot: &BootDesc,
    parsed: &ParsedArgs,
    manifest_dir: &Path,
) -> Result<BootAssets, cli::CliError> {
    let boot = effective_boot(boot, parsed, manifest_dir)?;
    let ctx = load_boot_context(
        &boot,
        manifest_dir,
        rhetsim_manifest::boot_plan::DEFAULT_DRAM_BASE,
    )
    .map_err(|error| cli::CliError::runtime(error.to_string()))?;
    let firmware = required_asset(&ctx, "firmware")?;
    let kernel = required_asset(&ctx, "kernel")?;
    let dtb = required_asset(&ctx, "DTB")?;
    let initrd = ctx
        .asset(rhetsim_manifest::BootAssetKind::Initrd)
        .map(|asset| asset.data.clone());
    // Scripted console timing and timed memory dumps are specified in guest
    // milliseconds; the guest converts mtime to time with the DTB timebase.
    let timebase_hz = timebase_from_dtb(&dtb).unwrap_or(TIMEBASE_HZ);
    Ok(BootAssets {
        firmware,
        kernel,
        dtb,
        initrd,
        timebase_hz,
    })
}

fn required_asset(
    ctx: &rhetsim_core::boot::BootContext,
    label: &str,
) -> Result<Vec<u8>, cli::CliError> {
    let kind = match label {
        "firmware" => rhetsim_manifest::BootAssetKind::Firmware,
        "kernel" => rhetsim_manifest::BootAssetKind::Kernel,
        "DTB" => rhetsim_manifest::BootAssetKind::Dtb,
        other => unreachable!("unknown required asset {other}"),
    };
    ctx.asset(kind)
        .map(|asset| asset.data.clone())
        .ok_or_else(|| cli::CliError::runtime(format!("Missing {label} asset in [boot]")))
}
