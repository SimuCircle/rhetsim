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
    attach_generic_virtio_iommu, attach_generic_virtio_pci, find_generic_pci_host,
    find_virtio_pci_host, generic_pci_msi_sender, PcieEndpointAttach, PcieEndpointAttached,
    PcieEndpointBuilder, PcieEndpointContext, PcieEndpointTranslation, VirtioPciAttach,
    VirtioPciAttached, VirtioPciHost, VirtioPciHostHandle,
};
pub use iommu::{viot_endpoint, AccessPlatformBackend, VIRTIO_F_ACCESS_PLATFORM};
pub use net::{net_backend, NetBackendKind, VirtioNetOps, VIRTIO_NET_PROVIDERS};
pub use transport::{
    iommu_function, mmio_unit, pci_function, pci_unit, pci_unit_lazy, virtio_function,
    VirtioBackendFactory, VirtioPciBindings, VirtioTransportOps, VIRTIO_TRANSPORT_PROVIDERS,
};

use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::GuestMem;

/// Component class kind for a host-attached virtio-iommu PCI function.
pub const VIRTIO_IOMMU_PCI_KIND: &str = "rhetsim-io-virtio-iommu-pci";

/// Standard virtio-mmio window size.
pub const VIRTIO_MMIO_SIZE: u64 = 0x1000;

pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VIRTIO_NET_F_MAC: u64 = 1 << 5;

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
    ) -> OmniResult<Option<u32>>;
    fn reset(&mut self);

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
