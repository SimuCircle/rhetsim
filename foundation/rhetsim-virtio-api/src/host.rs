//! Host-attach contract for virtio and generic PCIe endpoint components.

use crate::iommu::viot_endpoint;
use crate::{RxKicker, VirtioBackend};
use rhetsim_core::dma_port::{DmaFault, DmaPortGuestMem};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::iommu::{IommuAccess, IommuProgram};
use rhetsim_core::irq::{IrqLine, MsiSender};
use rhetsim_core::sync::MutexExt;
use rhetsim_pci::{IrqSinkMsiSender, PciFunction, PciHost};
use std::any::Any;
use std::sync::Arc;

/// Attachment request for one virtio-pci function.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtioPciAttach {
    /// Legacy INTx GSI routed to the machine interrupt controller.
    pub gsi: Option<u32>,
    /// Optional virtio-iommu unit id for DMA translation.
    pub iommu: Option<String>,
    /// Boundary-owned DMA port used for guest-memory accesses.
    pub dma_port: Option<DmaPortGuestMem>,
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
    /// Boundary-owned DMA port used by translated endpoint functions.
    pub dma_port: Option<DmaPortGuestMem>,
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

/// Shared TranslationDomain programming plus DMA port for an endpoint.
pub struct PcieEndpointTranslation {
    /// Boundary-owned TranslationDomain programming handle.
    pub program: Arc<dyn IommuProgram>,
    /// Boundary-owned DMA port used by translated functions.
    pub port: DmaPortGuestMem,
    /// First PCI bus covered by the IOMMU's VIOT range.
    pub range_start_bus: u8,
}

impl PcieEndpointTranslation {
    /// VIOT endpoint id for a PCI function inside this IOMMU's range.
    pub fn endpoint_id(&self, bdf: (u8, u8, u8)) -> u32 {
        viot_endpoint(bdf, self.range_start_bus)
    }

    /// Guest-memory view for one function, bound to its VIOT endpoint id.
    pub fn endpoint_memory(&self, bdf: (u8, u8, u8)) -> OmniResult<Arc<DmaPortGuestMem>> {
        let mem = self.port.clone();
        mem.set_stream(self.endpoint_id(bdf)).map_err(port_fault)?;
        Ok(Arc::new(mem))
    }

    /// Translate an IOVA for the function at `bdf` through the shared state.
    pub fn translate(
        &self,
        bdf: (u8, u8, u8),
        addr: u64,
        len: u64,
        access: IommuAccess,
    ) -> OmniResult<u64> {
        self.program
            .translate(self.endpoint_id(bdf), addr, len, access)
    }
}

fn port_fault(fault: DmaFault) -> OmniError {
    match fault {
        DmaFault::Translation(iova) => OmniError::AddressNotMapped(iova),
        DmaFault::Permission => OmniError::PermissionDenied("DMA port access denied".into()),
        other => OmniError::InvalidConfig(other.to_string()),
    }
}

/// Host-provided resources for building a PCIe endpoint function group.
pub struct PcieEndpointContext {
    /// Allocated root-port BDF for the primary function.
    pub bdf: (u8, u8, u8),
    /// Legacy INTx GSI for the root port.
    pub interrupt_line: u32,
    /// Outer guest memory without IOVA translation (DMA-port backed).
    pub guest_mem: Arc<DmaPortGuestMem>,
    /// Size of outer guest memory in bytes.
    pub guest_size: u64,
    /// MSI/MSI-X sink bound to the host interrupt controller.
    pub msi: Arc<dyn MsiSender>,
    /// Host RX wake-up callback for network backends.
    pub rx_kicker: Arc<dyn RxKicker>,
    /// Optional TranslationDomain boundary binding for endpoint functions.
    pub translation: Option<PcieEndpointTranslation>,
}

impl PcieEndpointContext {
    /// Guest-memory view for one function, translated through the bound
    /// TranslationDomain when present.
    pub fn endpoint_memory(&self, bdf: (u8, u8, u8)) -> OmniResult<Arc<DmaPortGuestMem>> {
        match &self.translation {
            Some(translation) => translation.endpoint_memory(bdf),
            None => Ok(Arc::clone(&self.guest_mem)),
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

    /// Attach a virtio-iommu function programming the shared TranslationDomain
    /// boundary `program`; dependent devices name `id` in their
    /// [`VirtioPciAttach::iommu`] field.
    fn attach_virtio_iommu(
        &self,
        id: &str,
        program: Arc<dyn IommuProgram>,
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
    let guard = unit.lock_or_recover();
    let handle = guard.shared_handle()?;
    handle
        .downcast::<VirtioPciHostHandle>()
        .ok()
        .map(|handle| Arc::clone(&handle.0))
}

/// Find the generic `PciHost` exposed by the unit `host_id`.
pub fn find_generic_pci_host(
    registry: &rhetsim_core::registry::UnitRegistry,
    host_id: &str,
) -> Option<Arc<std::sync::Mutex<PciHost>>> {
    let unit = registry.get(&rhetsim_core::unit::UnitId::new(host_id))?;
    let guard = unit.lock_or_recover();
    let handle = guard.shared_handle()?;
    handle.downcast::<std::sync::Mutex<PciHost>>().ok()
}

/// MSI/INTx sender for a generic PCI host endpoint bound to its manifest IRQ
/// line.
///
/// When `route` is present (an IrqDomain route sender), MSI writes go through
/// it while legacy INTx remains on the manifest line. Without `route`, MSI
/// messages pulse the manifest line directly and must carry that line/INTID.
pub fn generic_pci_msi_sender(
    line: &IrqLine,
    route: Option<Arc<dyn MsiSender>>,
) -> Arc<dyn MsiSender> {
    Arc::new(GenericPciMsiSender {
        line: line.clone(),
        route,
    })
}

struct GenericPciMsiSender {
    line: IrqLine,
    route: Option<Arc<dyn MsiSender>>,
}

impl MsiSender for GenericPciMsiSender {
    fn send_msi(&self, desc: &rhetsim_core::irq::MsiDesc) -> OmniResult<()> {
        match &self.route {
            Some(route) => route.send_msi(desc),
            None => IrqSinkMsiSender::new(Arc::clone(&self.line.sink), Some(self.line.irq_num))
                .send_msi(desc),
        }
    }

    fn set_irq_line(&self, _gsi: u32, level: bool) -> OmniResult<()> {
        if level {
            self.line.sink.raise(self.line.irq_num)
        } else {
            self.line.sink.lower(self.line.irq_num)
        }
    }
}

/// Attach a virtio-pci function to a generic `PciHost`, allocating the next
/// root-port BDF.
pub fn attach_generic_virtio_pci(
    host: &Arc<std::sync::Mutex<PciHost>>,
    gsi: u32,
    backend: Box<dyn VirtioBackend>,
    guest_mem: Arc<dyn rhetsim_core::mem::GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> OmniResult<(u8, u8, u8)> {
    let mut pci = host.lock_or_recover();
    let bdf = pci.next_bdf().ok_or_else(|| {
        OmniError::InvalidConfig("no free PCIe root port for virtio-pci function".into())
    })?;
    let function = crate::transport::pci_function(bdf, gsi, backend, guest_mem, msi)?;
    pci.add_device(function)?;
    Ok(bdf)
}

/// Attach a virtio-iommu function to a generic `PciHost`, allocating the next
/// root-port BDF.
pub fn attach_generic_virtio_iommu(
    host: &Arc<std::sync::Mutex<PciHost>>,
    gsi: u32,
    program: Arc<dyn IommuProgram>,
    guest_mem: Arc<dyn rhetsim_core::mem::GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> OmniResult<(u8, u8, u8)> {
    let mut pci = host.lock_or_recover();
    let bdf = pci.next_bdf().ok_or_else(|| {
        OmniError::InvalidConfig("no free PCIe root port for virtio-iommu function".into())
    })?;
    let function = crate::transport::iommu_function(bdf, gsi, program, guest_mem, msi)?;
    pci.add_device(function)?;
    Ok(bdf)
}
