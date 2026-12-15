//! VirtIO device framework.
//!
//! `pci` contains the virtio-pci (modern, MSI-X) transport, `mmio` the modern
//! virtio-mmio (version 2) transport, and `virtqueue` the split virtqueue
//! engine they share. Device backends live in `rhetsim-virtio-net`,
//! `rhetsim-virtio-blk`, `rhetsim-virtio-console` and `rhetsim-virtio-rng`;
//! `rhetsim-virtio-console` also keeps the legacy MMIO console device used by
//! the heterogeneous reference platforms.

pub fn register() {}

/// Component class kind for a host-attached virtio-iommu PCI function.
pub const VIRTIO_IOMMU_PCI_KIND: &str = "rhetsim-io-virtio-iommu-pci";

/// Callback used by host-side readers to make a vCPU poll a receive queue.
pub trait RxKicker: Send + Sync {
    fn kick(&self);
}

/// A kicker for devices whose receive queue is fed synchronously.
pub struct NullKicker;

impl RxKicker for NullKicker {
    fn kick(&self) {}
}

pub mod host;
pub mod iommu;
pub mod mmio;
pub mod pci;
pub mod virtqueue;

pub use host::{
    PcieEndpointAttach, PcieEndpointAttached, PcieEndpointBuilder, PcieEndpointContext,
    PcieEndpointIommu, VirtioPciAttach, VirtioPciAttached, VirtioPciHost, VirtioPciHostHandle,
};
pub use iommu::{
    viot_endpoint, AccessPlatformBackend, IovaGuestMem, IovaMap, VirtioIommu,
    VIRTIO_F_ACCESS_PLATFORM,
};
pub use mmio::{BusGuestMem, VirtioMmio, VirtioMmioUnit, VIRTIO_MMIO_SIZE};
pub use pci::{
    BackendStats, VirtioBackend, VirtioDesc, VirtioPci, VirtioPciUnit, VIRTIO_F_VERSION_1,
    VIRTIO_NET_F_MAC,
};
