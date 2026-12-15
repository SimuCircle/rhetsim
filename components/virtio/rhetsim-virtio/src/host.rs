//! Generic host-attach interface for virtio-pci device components.
//!
//! A machine core that owns a virtio-pci root complex (for example the x86
//! KVM machine core) exposes [`VirtioPciHost`] through `Unit::shared_handle`
//! as a [`VirtioPciHostHandle`]. Device units look the host up by unit id at
//! realize time; they do not depend on the concrete machine-core crate.

use crate::iommu::{viot_endpoint, IovaGuestMem, IovaMap};
use crate::{RxKicker, VirtioBackend};
use rhetsim_bus_pci::PciFunction;
use rhetsim_core::error::OmniResult;
use rhetsim_core::irq::MsiSender;
use rhetsim_core::mem::GuestMem;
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

/// Attachment request for an arbitrary PCIe endpoint function group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcieEndpointAttach {
    /// Optional virtio-iommu unit id for DMA translation.
    pub iommu: Option<String>,
}

/// Result of attaching a PCIe endpoint function group to a host machine core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcieEndpointAttached {
    /// PCI bus number of the endpoint's root port.
    pub bus: u8,
    /// PCI device number.
    pub device: u8,
    /// PCI function number of the primary function.
    pub function: u8,
    /// Legacy INTx GSI routed through ACPI for the endpoint's root port.
    pub gsi: u32,
}

/// Named virtio-iommu binding handed to a PCIe endpoint builder.
pub struct PcieEndpointIommu {
    /// Shared IOVA mapping table programmed through the virtio-iommu unit.
    pub map: Arc<IovaMap>,
    /// First PCI bus covered by the IOMMU's VIOT range.
    pub range_start_bus: u8,
}

impl PcieEndpointIommu {
    /// VIOT endpoint id for a PCI function inside this IOMMU's range.
    pub fn endpoint_id(&self, bdf: (u8, u8, u8)) -> u32 {
        viot_endpoint(bdf, self.range_start_bus)
    }
}

/// Host-provided resources for building a PCIe endpoint function group.
pub struct PcieEndpointContext {
    /// Allocated root-port BDF for the primary function.
    pub bdf: (u8, u8, u8),
    /// Legacy INTx GSI for the root port.
    pub interrupt_line: u32,
    /// Raw outer guest memory (DMA view for device-internal engines).
    pub guest_mem: Arc<dyn GuestMem>,
    /// Size of outer guest memory in bytes.
    pub guest_size: u64,
    /// MSI/MSI-X sink bound to the host interrupt controller.
    pub msi: Arc<dyn MsiSender>,
    /// Host RX wake-up callback for network backends.
    pub rx_kicker: Arc<dyn RxKicker>,
    /// Optional virtio-iommu route bound to the endpoint.
    pub iommu: Option<PcieEndpointIommu>,
}

impl PcieEndpointContext {
    /// Guest-memory view for one function, translated through the bound
    /// virtio-iommu when present.
    pub fn endpoint_memory(&self, bdf: (u8, u8, u8)) -> Arc<dyn GuestMem> {
        match &self.iommu {
            Some(iommu) => Arc::new(IovaGuestMem::with_endpoint(
                Arc::clone(&self.guest_mem),
                Arc::clone(&iommu.map),
                iommu.endpoint_id(bdf),
            )),
            None => Arc::clone(&self.guest_mem),
        }
    }
}

/// Builder invoked by the host with the allocated endpoint context.
pub type PcieEndpointBuilder =
    Box<dyn FnOnce(&PcieEndpointContext) -> OmniResult<Vec<Box<dyn PciFunction>>> + Send + 'static>;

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

    /// Allocate a root port, invoke `build` with the host context, and mount
    /// every returned PCIe function.
    fn attach_pcie_endpoint(
        &self,
        id: &str,
        attach: &PcieEndpointAttach,
        build: PcieEndpointBuilder,
    ) -> OmniResult<PcieEndpointAttached>;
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
