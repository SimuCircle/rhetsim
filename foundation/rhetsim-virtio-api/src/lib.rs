//! Virtio contract API shared by device backends, transports and hosts.
//!
//! Device model crates implement [`VirtioBackend`] and depend only on this
//! crate; host machine cores implement [`host::VirtioPciHost`]; transport
//! implementations (virtio-pci, virtio-mmio, virtio-iommu) remain in their
//! component crate and register through [`register_virtio_transport!`].

pub mod host;
pub mod iommu;
pub mod net;
pub mod transport;

pub use host::{
    attach_generic_virtio_iommu, attach_generic_virtio_pci, attach_generic_virtio_pci_bound,
    find_generic_pci_host, find_virtio_pci_host, generic_pci_msi_sender, PcieEndpointAttach,
    PcieEndpointAttached, PcieEndpointBuilder, PcieEndpointContext, PcieEndpointTranslation,
    VirtioPciAttach, VirtioPciAttached, VirtioPciHost, VirtioPciHostHandle,
};
pub use iommu::{viot_endpoint, AccessPlatformBackend, VIRTIO_F_ACCESS_PLATFORM};
pub use net::{net_backend, NetBackendKind, VirtioNetOps, VIRTIO_NET_PROVIDERS};
pub use transport::{
    iommu_function, mmio_unit, mmio_unit_declared_caps, pci_function, pci_unit,
    pci_unit_declared_caps, pci_unit_lazy, virtio_function, VirtioBackendFactory,
    VirtioPciBindings, VirtioTransportOps, VIRTIO_TRANSPORT_PROVIDERS,
};

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::mem::GuestMem;

/// Component class kind for a host-attached virtio-iommu PCI function.
pub const VIRTIO_IOMMU_PCI_KIND: &str = "rhetsim-io-virtio-iommu-pci";

/// Standard virtio-mmio window size.
pub const VIRTIO_MMIO_SIZE: u64 = 0x1000;

pub const VIRTIO_F_NOTIFY_ON_EMPTY: u64 = 1 << 24;
pub const VIRTIO_F_ANY_LAYOUT: u64 = 1 << 27;
pub const VIRTIO_F_INDIRECT_DESC: u64 = 1 << 28;
pub const VIRTIO_F_EVENT_IDX: u64 = 1 << 29;
pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VIRTIO_NET_F_MAC: u64 = 1 << 5;

/// Virtio device status bits.
pub const VIRTIO_STATUS_ACKNOWLEDGE: u8 = 1;
pub const VIRTIO_STATUS_DRIVER: u8 = 2;
pub const VIRTIO_STATUS_DRIVER_OK: u8 = 4;
pub const VIRTIO_STATUS_FEATURES_OK: u8 = 8;
pub const VIRTIO_STATUS_DEVICE_NEEDS_RESET: u8 = 64;
pub const VIRTIO_STATUS_FAILED: u8 = 128;

/// Validate a driver-selected feature subset against the offered features.
///
/// Modern virtio transports require `VIRTIO_F_VERSION_1`; unsupported bits are
/// rejected instead of silently masked.
pub fn validate_negotiated_features(supported: u64, requested: u64) -> RhetResult<()> {
    let unsupported = requested & !supported;
    if unsupported != 0 {
        return Err(RhetError::InvalidConfig(format!(
            "virtio driver requested unsupported features {unsupported:#x} (device offers {supported:#x})"
        )));
    }
    if requested & VIRTIO_F_VERSION_1 == 0 {
        return Err(RhetError::InvalidConfig(
            "virtio driver must negotiate VIRTIO_F_VERSION_1".to_string(),
        ));
    }
    Ok(())
}

/// Validate a device status write, negotiating features on `FEATURES_OK`.
///
/// On failure the returned status has `FEATURES_OK` cleared (and `DRIVER_OK`
/// cannot be set without it), matching the modern virtio handshake.
pub fn apply_status_write(
    backend: &mut dyn VirtioBackend,
    driver_features: u64,
    mut status: u8,
) -> u8 {
    if status & VIRTIO_STATUS_FEATURES_OK != 0
        && backend.negotiate_features(driver_features).is_err()
    {
        status &= !VIRTIO_STATUS_FEATURES_OK;
    }
    if status & VIRTIO_STATUS_DRIVER_OK != 0 && status & VIRTIO_STATUS_FEATURES_OK == 0 {
        status &= !VIRTIO_STATUS_DRIVER_OK;
    }
    status
}

/// Callback used by host-side readers to make a vCPU poll a receive queue.
pub trait RxKicker: Send + Sync {
    fn kick(&self);
}

/// A kicker for devices whose receive queue is fed synchronously.
pub struct NullKicker;

impl RxKicker for NullKicker {
    fn kick(&self) {}
}

/// One split-virtqueue descriptor.
#[derive(Clone, Copy)]
pub struct VirtioDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
}

/// Backend counters for benchmarks and evidence harnesses.
///
/// Transports never consume these; a device that wants to expose statistics
/// overrides [`VirtioBackend::stats`] and reports the counters of successful
/// data-plane operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackendStats {
    pub frames_tx: u64,
    pub bytes_tx: u64,
    pub frames_rx: u64,
    pub bytes_rx: u64,
}

/// virtio-pci device function contract used by endpoint adapters.
///
/// Extends the generic PCI function interface with device-reset and
/// data-plane stats hooks. The concrete transport stays in its component
/// crate and is reached through the runtime transport provider.
pub trait VirtioPciFunction: rhetsim_pci::PciFunction {
    /// Mark this function as part of a multifunction device.
    fn set_multifunction(&mut self);
    /// Set the legacy INTx Interrupt Line register.
    fn set_interrupt_line(&mut self, line: u8);
    /// Reset device state after a function-level reset.
    fn reset_vf(&mut self);
    /// Backend data-plane counters, when exposed.
    fn backend_stats(&self) -> Option<BackendStats>;
}

/// Device backend driven by a virtio transport.
pub trait VirtioBackend: Send {
    fn device_type(&self) -> u16;
    fn class_code(&self) -> u32;
    fn features(&self) -> u64;
    fn num_queues(&self) -> u16;
    fn config_read(&self, offset: u64) -> u8;
    fn handles_queue(&self, _queue: u16) -> bool {
        true
    }

    /// Queue that receives host-side packets, if this device has one.
    fn rx_queue(&self) -> Option<u16> {
        None
    }
    /// Begin one transport notification batch.
    ///
    /// Backends with per-notify resource budgets can reset them here; the
    /// transport calls this once before draining the available ring.
    fn begin_notify(&mut self) {}
    /// Process one available descriptor chain.
    ///
    /// `Some(len)` consumes the chain and reports the number of bytes written
    /// to the used ring; `None` leaves it available (for example an RX queue
    /// with no packet ready).
    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>>;
    fn reset(&mut self);

    /// Whether an asynchronous backend operation is pending and should be
    /// retried by host polling (without requiring a new guest kick).
    fn has_pending(&self) -> bool {
        false
    }

    /// Validate and apply the driver-negotiated feature subset.
    ///
    /// The transport calls this when the driver writes `FEATURES_OK`. The
    /// default requires a subset of [`Self::features`] including
    /// `VIRTIO_F_VERSION_1`; wrappers/devices may override to record the
    /// negotiated mask or reject invalid combinations.
    fn negotiate_features(&mut self, features: u64) -> RhetResult<()> {
        validate_negotiated_features(self.features(), features)
    }

    /// Optional data-plane counters (benchmarks and evidence harnesses).
    fn stats(&self) -> Option<BackendStats> {
        None
    }
}

#[doc(hidden)]
pub use linkme;

/// Register the transport implementation used by [`transport`] helpers.
///
/// The macro hides the `linkme` dependency from component crates.
#[macro_export]
macro_rules! register_virtio_transport {
    ($factory:path, $name:ident) => {
        #[$crate::linkme::distributed_slice($crate::VIRTIO_TRANSPORT_PROVIDERS)]
        #[linkme(crate = $crate::linkme)]
        static $name: fn() -> &'static $crate::VirtioTransportOps = $factory;
    };
}
