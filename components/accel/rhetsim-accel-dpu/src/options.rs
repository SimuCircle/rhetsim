//! Standalone endpoint options and inner OS image bundle helpers.

use crate::memory::DpuMemory;
use crate::regs::{
    INNER_DRAM_BASE, INNER_OS_DRAM_SIZE, INNER_OS_DTB_ADDR, INNER_OS_FW_ADDR, INNER_OS_INITRD_ADDR,
    INNER_OS_KERNEL_ADDR, SHARED_WINDOW_BASE, SHARED_WINDOW_SIZE,
};
use rhetsim_fdt::{patch_chosen_bytes, ChosenPatch};
use rhetsim_kit::error::OmniError;
use rhetsim_kit::function_reset::FunctionResetSink;
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio_api::{NetBackendKind, NullKicker, RxKicker};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Files in an inner OS bundle directory.
const INNER_OS_FW_FILE: &str = "fw_jump.bin";
const INNER_OS_KERNEL_FILE: &str = "Image";
const INNER_OS_DTB_FILE: &str = "inner.dtb";
const INNER_OS_INITRD_FILE: &str = "initramfs.cpio";

/// Inner OpenSBI/Linux boot artifacts.
///
/// The DTB is patched with the initrd range when the bundle is loaded so the
/// device only has to place the four images at their fixed addresses.
#[derive(Debug, Clone)]
pub struct InnerOsBundle {
    pub firmware: Vec<u8>,
    pub kernel: Vec<u8>,
    pub dtb: Vec<u8>,
    pub initrd: Vec<u8>,
}

impl InnerOsBundle {
    /// Read `fw_jump.bin`, `Image`, `inner.dtb` and `initramfs.cpio` from a
    /// bundle directory and patch `/chosen` with the initrd range.
    pub fn load(dir: &Path) -> rhetsim_kit::error::OmniResult<Self> {
        let firmware = read_bundle_file(dir, INNER_OS_FW_FILE)?;
        let kernel = read_bundle_file(dir, INNER_OS_KERNEL_FILE)?;
        let dtb = read_bundle_file(dir, INNER_OS_DTB_FILE)?;
        let initrd = read_bundle_file(dir, INNER_OS_INITRD_FILE)?;
        let initrd_end = INNER_OS_INITRD_ADDR
            .checked_add(initrd.len() as u64)
            .ok_or_else(|| {
                rhetsim_kit::error::OmniError::InvalidConfig(
                    "inner OS initrd range overflows".into(),
                )
            })?;
        let dtb = patch_chosen_bytes(
            &dtb,
            &ChosenPatch {
                bootargs: None,
                initrd: Some((INNER_OS_INITRD_ADDR, initrd_end)),
            },
        )
        .map_err(|error| {
            rhetsim_kit::error::OmniError::InvalidConfig(format!(
                "patch inner OS DTB {}: {error}",
                dir.display()
            ))
        })?;
        Ok(Self {
            firmware,
            kernel,
            dtb,
            initrd,
        })
    }
}

fn read_bundle_file(dir: &Path, name: &str) -> rhetsim_kit::error::OmniResult<Vec<u8>> {
    let path = dir.join(name);
    std::fs::read(&path).map_err(|error| {
        rhetsim_kit::error::OmniError::InvalidConfig(format!(
            "read inner OS bundle file '{}': {error}",
            path.display()
        ))
    })
}

/// Virtio-net packet backend for the SR-IOV VF data plane.
pub struct VfNetConfig {
    pub kind: NetBackendKind,
    pub kicker: Arc<dyn RxKicker>,
}

impl VfNetConfig {
    pub fn new(kind: NetBackendKind, kicker: Arc<dyn RxKicker>) -> Self {
        Self { kind, kicker }
    }

    /// A configuration whose VFs accept no traffic (model tests).
    pub fn null() -> Self {
        Self::new(NetBackendKind::Null, Arc::new(NullKicker))
    }
}

impl Default for VfNetConfig {
    fn default() -> Self {
        Self::null()
    }
}

/// Options for the endpoint. DMA is enabled when guest memory is supplied.
pub struct RiscvSocOptions {
    pub guest_mem: Option<Arc<dyn GuestMem>>,
    pub guest_size: u64,
    /// Bare-metal firmware image for standalone device construction.
    pub firmware: Option<Arc<Vec<u8>>>,
    /// Opt into the OpenSBI/Linux inner boot for standalone construction.
    pub inner_os: Option<Arc<InnerOsBundle>>,
    /// Standalone inner UART log path (accepted for API compatibility).
    pub inner_uart_log: Option<PathBuf>,
    /// Standalone inner UART input path (accepted for API compatibility).
    pub inner_uart_input: Option<PathBuf>,
    /// Map outer guest RAM into the inner SoC and run the M5-D service.
    pub inner_virtio: bool,
    /// Number of SR-IOV VFs advertised by the PF (0–4, default 1).
    pub sriov_vfs: u16,
    /// Virtio-net VF data plane. `None` keeps the generic SR-IOV VF
    /// personality (config space only).
    pub vf_net: Option<VfNetConfig>,
    /// Optional function-reset routing owned by a `pcie_function` boundary.
    pub flr_sink: Option<Arc<dyn FunctionResetSink>>,
}

impl Default for RiscvSocOptions {
    fn default() -> Self {
        Self {
            guest_mem: None,
            guest_size: 0,
            firmware: default_firmware(),
            inner_os: None,
            inner_uart_log: None,
            inner_uart_input: None,
            inner_virtio: false,
            sriov_vfs: 1,
            vf_net: None,
            flr_sink: None,
        }
    }
}

fn default_firmware() -> Option<Arc<Vec<u8>>> {
    None
}

pub(super) fn load_inner_os_images(
    dram: &DpuMemory,
    bundle: &InnerOsBundle,
) -> rhetsim_kit::error::OmniResult<()> {
    let images = [
        ("firmware", INNER_OS_FW_ADDR, bundle.firmware.as_slice()),
        ("kernel", INNER_OS_KERNEL_ADDR, bundle.kernel.as_slice()),
        ("DTB", INNER_OS_DTB_ADDR, bundle.dtb.as_slice()),
        ("initrd", INNER_OS_INITRD_ADDR, bundle.initrd.as_slice()),
    ];
    let dram_end = INNER_DRAM_BASE + INNER_OS_DRAM_SIZE as u64;
    let window_end = SHARED_WINDOW_BASE + SHARED_WINDOW_SIZE;
    for (name, addr, data) in images {
        if data.is_empty() {
            return Err(OmniError::InvalidConfig(format!(
                "inner OS {name} image is empty"
            )));
        }
        let end = addr.checked_add(data.len() as u64).ok_or_else(|| {
            OmniError::InvalidConfig(format!("inner OS {name} image range overflows"))
        })?;
        if addr < INNER_DRAM_BASE || end > dram_end {
            return Err(OmniError::InvalidConfig(format!(
                "inner OS {name} image {addr:#x}..{end:#x} is outside inner DRAM"
            )));
        }
        if ranges_overlap(addr, end, SHARED_WINDOW_BASE, window_end) {
            return Err(OmniError::InvalidConfig(format!(
                "inner OS {name} image overlaps the shared window"
            )));
        }
    }
    for (index, (first_name, first_addr, first)) in images.iter().enumerate() {
        let first_end = *first_addr + first.len() as u64;
        for (second_name, second_addr, second) in images.iter().skip(index + 1) {
            let second_end = *second_addr + second.len() as u64;
            if ranges_overlap(*first_addr, first_end, *second_addr, second_end) {
                return Err(OmniError::InvalidConfig(format!(
                    "inner OS images {first_name} and {second_name} overlap"
                )));
            }
        }
    }
    for (name, addr, data) in images {
        dram.write_bytes(addr - INNER_DRAM_BASE, data)
            .map_err(|error| {
                OmniError::Internal(format!("load inner OS {name} image into DRAM: {error}"))
            })?;
    }
    Ok(())
}

fn ranges_overlap(first_start: u64, first_end: u64, second_start: u64, second_end: u64) -> bool {
    first_start < second_end && second_start < first_end
}
