//! Standalone endpoint options.

use rhetsim_kit::boot::BootContext;
use rhetsim_kit::function_reset::FunctionResetSink;
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio_api::{NetBackendKind, NullKicker, RxKicker};
use std::path::PathBuf;
use std::sync::Arc;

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
    /// Preloaded inner OpenSBI/Linux boot assets for standalone construction.
    ///
    /// Presence selects inner-OS mode (64 MiB inner DRAM and shared DMA
    /// window). The platform loads and patches these assets before
    /// construction; the device only places them into inner memory.
    pub inner_os: Option<Arc<BootContext>>,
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
