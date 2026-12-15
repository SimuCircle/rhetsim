//! Generic host-attach interface for virtio-pci device components.
//!
//! A machine core that owns a virtio-pci root complex (for example the x86
//! KVM machine core) exposes [`VirtioPciHost`] through `Unit::shared_handle`
//! as a [`VirtioPciHostHandle`]. Device units look the host up by unit id at
//! realize time; they do not depend on the concrete machine-core crate.

use crate::{RxKicker, VirtioBackend};
use rhetsim_core::error::OmniResult;
use std::any::Any;
use std::sync::Arc;

/// Attachment request for one virtio-pci function.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtioPciAttach {
    /// Legacy INTx GSI routed to the machine interrupt controller.
    ///
    /// Manifests wire this explicitly through an IRQ bus connection; the host
    /// validates it against the root-port GSI exposed through ACPI.
    pub gsi: Option<u32>,
    /// Optional virtio-iommu unit id for DMA translation.
    pub iommu: Option<String>,
}

/// Result of attaching a virtio-pci function to a host machine core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioPciAttached {
    /// PCI bus number.
    pub bus: u8,
    /// PCI device number.
    pub device: u8,
    /// PCI function number.
    pub function: u8,
    /// Legacy INTx GSI.
    pub gsi: u32,
}

/// Transport interface implemented by machine cores that host virtio-pci.
pub trait VirtioPciHost: Send + Sync {
    /// Install process signal handlers needed for host-side RX wakeups.
    fn prepare_host_io(&self);

    /// Wake-up callback for host-side network receive queues.
    fn rx_kicker(&self) -> Arc<dyn RxKicker>;

    /// Claim sole ownership of host stdin for a console device.
    fn claim_host_stdin(&self);

    /// Attach a virtio-pci function backed by `backend`.
    fn attach_virtio_pci(
        &self,
        id: &str,
        backend: Box<dyn VirtioBackend>,
        attach: &VirtioPciAttach,
    ) -> OmniResult<VirtioPciAttached>;

    /// Attach a virtio-iommu function; dependent devices name `id` in their
    /// [`VirtioPciAttach::iommu`] field.
    fn attach_virtio_iommu(
        &self,
        id: &str,
        attach: &VirtioPciAttach,
    ) -> OmniResult<VirtioPciAttached>;
}

/// Type-erased wrapper returned from `Unit::shared_handle`.
#[derive(Clone)]
pub struct VirtioPciHostHandle(pub Arc<dyn VirtioPciHost>);

impl VirtioPciHostHandle {
    /// Wrap a host implementation for exposure through `Unit::shared_handle`.
    pub fn erase(host: Arc<dyn VirtioPciHost>) -> Arc<dyn Any + Send + Sync> {
        Arc::new(Self(host))
    }
}

/// Find the virtio-pci host service exposed by the unit `host_id`.
pub fn find_virtio_pci_host(
    registry: &rhetsim_core::registry::UnitRegistry,
    host_id: &str,
) -> Option<Arc<dyn VirtioPciHost>> {
    let unit = registry.get(&rhetsim_core::unit::UnitId::new(host_id))?;
    let guard = unit.lock().ok()?;
    let handle = guard.shared_handle()?;
    handle
        .downcast::<VirtioPciHostHandle>()
        .ok()
        .map(|handle| Arc::clone(&handle.0))
}
