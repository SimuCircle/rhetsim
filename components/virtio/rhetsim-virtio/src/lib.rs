//! VirtIO device framework.
//!
//! The device API and host-attach contract live in `rhetsim-virtio-api`.
//! This component crate owns the concrete transports and device models:
//! `pci` is the virtio-pci (modern, MSI-X) transport, `mmio` the modern
//! virtio-mmio (version 2) transport, and `virtqueue` the split virtqueue
//! engine they share. Device backends live in backend components that depend
//! only on the API crate; host machine cores implement [`VirtioPciHost`].

pub mod host;
pub mod iommu;
pub mod mmio;
pub mod pci;
pub mod virtqueue;

pub use host::{
    find_virtio_pci_host, PcieEndpointAttach, PcieEndpointAttached, PcieEndpointBuilder,
    PcieEndpointContext, PcieEndpointTranslation, VirtioPciAttach, VirtioPciAttached,
    VirtioPciHost, VirtioPciHostHandle,
};
pub use iommu::VirtioIommu;
pub use mmio::{VirtioMmio, VirtioMmioUnit};
pub use pci::{
    BackendStats, VirtioBackend, VirtioDesc, VirtioPci, VirtioPciUnit, VIRTIO_F_EVENT_IDX,
    VIRTIO_F_VERSION_1, VIRTIO_NET_F_MAC,
};
pub use rhetsim_kit::iommu::IommuProgram;
pub use rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem;
pub use rhetsim_virtio_api::iommu::{viot_endpoint, AccessPlatformBackend};
pub use rhetsim_virtio_api::{
    NullKicker, RxKicker, VirtioBackendFactory, VirtioPciBindings, VIRTIO_F_ACCESS_PLATFORM,
    VIRTIO_IOMMU_PCI_KIND, VIRTIO_MMIO_SIZE,
};

use rhetsim_kit::error::RhetError;

static TRANSPORT_OPS: rhetsim_virtio_api::VirtioTransportOps =
    rhetsim_virtio_api::VirtioTransportOps {
        mmio_unit: |id, kind, base, size, backend| {
            Box::new(mmio::VirtioMmioUnit::new(id, kind, base, size, backend))
        },
        pci_unit: |id, kind, host, backend, bindings| {
            Box::new(
                pci::VirtioPciUnit::new(id, kind, host, backend)
                    .with_iommu(bindings.iommu)
                    .with_irq_route(bindings.irq_domain, bindings.stream_id),
            )
        },
        pci_unit_lazy: |id, kind, host, factory, bindings| {
            Box::new(
                pci::VirtioPciUnit::new_lazy_boxed(id, kind, host, factory)
                    .with_iommu(bindings.iommu)
                    .with_irq_route(bindings.irq_domain, bindings.stream_id),
            )
        },
        pci_function: make_pci_function,
        iommu_function: make_iommu_function,
        virtio_function: make_virtio_function,
        mmio_unit_caps: <mmio::VirtioMmioUnit as rhetsim_kit::unit::UnitCapsSchema>::declared_caps,
        pci_unit_caps: <pci::VirtioPciUnit as rhetsim_kit::unit::UnitCapsSchema>::declared_caps,
    };

fn make_pci_function(
    bdf: (u8, u8, u8),
    gsi: u32,
    backend: Box<dyn VirtioBackend>,
    guest_mem: std::sync::Arc<dyn rhetsim_kit::mem::GuestMem>,
    msi: std::sync::Arc<dyn rhetsim_kit::rhetsim_core::irq::MsiSender>,
) -> rhetsim_kit::error::RhetResult<Box<dyn rhetsim_pci::PciFunction>> {
    let mut device = pci::VirtioPci::new(bdf, backend, guest_mem, msi);
    device.set_interrupt_line(
        u8::try_from(gsi).map_err(|_| {
            RhetError::InvalidConfig(format!("virtio device GSI {gsi} exceeds 255"))
        })?,
    );
    Ok(Box::new(device))
}

fn make_virtio_function(
    bdf: (u8, u8, u8),
    backend: Box<dyn VirtioBackend>,
    guest_mem: std::sync::Arc<dyn rhetsim_kit::mem::GuestMem>,
    msi: std::sync::Arc<dyn rhetsim_kit::rhetsim_core::irq::MsiSender>,
) -> rhetsim_kit::error::RhetResult<Box<dyn rhetsim_virtio_api::VirtioPciFunction>> {
    Ok(Box::new(pci::VirtioPci::new(bdf, backend, guest_mem, msi)))
}

fn make_iommu_function(
    bdf: (u8, u8, u8),
    gsi: u32,
    program: std::sync::Arc<dyn rhetsim_kit::iommu::IommuProgram>,
    guest_mem: std::sync::Arc<dyn rhetsim_kit::mem::GuestMem>,
    msi: std::sync::Arc<dyn rhetsim_kit::rhetsim_core::irq::MsiSender>,
) -> rhetsim_kit::error::RhetResult<Box<dyn rhetsim_pci::PciFunction>> {
    make_pci_function(
        bdf,
        gsi,
        Box::new(iommu::VirtioIommu::new(program)),
        guest_mem,
        msi,
    )
}

fn transport_ops() -> &'static rhetsim_virtio_api::VirtioTransportOps {
    &TRANSPORT_OPS
}

rhetsim_virtio_api::register_virtio_transport!(transport_ops, VIRTIO_TRANSPORT_REGISTRATION);
