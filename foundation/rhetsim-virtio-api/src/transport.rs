//! Runtime binding from API helpers to the linked transport component.

use crate::{RxKicker, VirtioBackend, VirtioPciFunction};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::iommu::IommuProgram;
use rhetsim_core::irq::MsiSender;
use rhetsim_core::mem::GuestMem;
use rhetsim_core::unit::{Unit, UnitCaps};
use rhetsim_pci::PciFunction;
use std::sync::Arc;

/// Lazy backend factory evaluated with the host's RX kicker at realize time.
pub type VirtioBackendFactory =
    Box<dyn FnOnce(Arc<dyn RxKicker>) -> RhetResult<Box<dyn VirtioBackend>> + Send>;

/// Optional manifest bindings for a virtio-pci function unit.
#[derive(Debug, Clone, Default)]
pub struct VirtioPciBindings {
    /// Optional virtio-iommu unit id for DMA translation.
    pub iommu: Option<String>,
    /// Optional IrqDomain boundary id for MSI/MSI-X routing.
    pub irq_domain: Option<String>,
    /// Stream id used with `irq_domain` routes.
    pub stream_id: Option<u32>,
}

pub type MmioUnitFactory =
    fn(&str, &'static str, u64, u64, Box<dyn VirtioBackend>) -> Box<dyn Unit>;
pub type PciUnitFactory =
    fn(&str, &'static str, String, Box<dyn VirtioBackend>, VirtioPciBindings) -> Box<dyn Unit>;
pub type PciUnitLazyFactory =
    fn(&str, &'static str, String, VirtioBackendFactory, VirtioPciBindings) -> Box<dyn Unit>;
pub type PciFunctionFactory = fn(
    (u8, u8, u8),
    u32,
    Box<dyn VirtioBackend>,
    Arc<dyn GuestMem>,
    Arc<dyn MsiSender>,
) -> RhetResult<Box<dyn PciFunction>>;
pub type IommuFunctionFactory = fn(
    (u8, u8, u8),
    u32,
    Arc<dyn IommuProgram>,
    Arc<dyn GuestMem>,
    Arc<dyn MsiSender>,
) -> RhetResult<Box<dyn PciFunction>>;
pub type VirtioFunctionFactory = fn(
    (u8, u8, u8),
    Box<dyn VirtioBackend>,
    Arc<dyn GuestMem>,
    Arc<dyn MsiSender>,
) -> RhetResult<Box<dyn VirtioPciFunction>>;

/// Functions supplied by the linked virtio transport component.
pub struct VirtioTransportOps {
    pub mmio_unit: MmioUnitFactory,
    pub pci_unit: PciUnitFactory,
    pub pci_unit_lazy: PciUnitLazyFactory,
    pub pci_function: PciFunctionFactory,
    pub iommu_function: IommuFunctionFactory,
    pub virtio_function: VirtioFunctionFactory,
    /// Static capability schema of the concrete virtio-mmio unit.
    pub mmio_unit_caps: fn() -> UnitCaps,
    /// Static capability schema of the concrete virtio-pci unit.
    pub pci_unit_caps: fn() -> UnitCaps,
}

/// Distributed slice populated by `register_virtio_transport!`.
#[linkme::distributed_slice]
pub static VIRTIO_TRANSPORT_PROVIDERS: [fn() -> &'static VirtioTransportOps] = [..];

fn ops() -> RhetResult<&'static VirtioTransportOps> {
    VIRTIO_TRANSPORT_PROVIDERS
        .iter()
        .next()
        .map(|factory| factory())
        .ok_or(RhetError::NotSupported(
            "no virtio transport component is linked into this build",
        ))
}

/// Declared capabilities of the linked virtio-mmio transport unit.
pub fn mmio_unit_declared_caps() -> UnitCaps {
    VIRTIO_TRANSPORT_PROVIDERS
        .iter()
        .next()
        .map(|factory| (factory().mmio_unit_caps)())
        .unwrap_or_else(|| UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
}

/// Declared capabilities of the linked virtio-pci transport unit.
pub fn pci_unit_declared_caps() -> UnitCaps {
    VIRTIO_TRANSPORT_PROVIDERS
        .iter()
        .next()
        .map(|factory| (factory().pci_unit_caps)())
        .unwrap_or_else(UnitCaps::empty)
}

/// Build a modern virtio-mmio transport unit.
pub fn mmio_unit(
    id: &str,
    kind: &'static str,
    base: u64,
    size: u64,
    backend: Box<dyn VirtioBackend>,
) -> RhetResult<Box<dyn Unit>> {
    Ok((ops()?.mmio_unit)(id, kind, base, size, backend))
}

/// Build a virtio-pci function unit.
pub fn pci_unit(
    id: &str,
    kind: &'static str,
    host: String,
    backend: Box<dyn VirtioBackend>,
    bindings: VirtioPciBindings,
) -> RhetResult<Box<dyn Unit>> {
    Ok((ops()?.pci_unit)(id, kind, host, backend, bindings))
}

/// Build a virtio-pci function unit with a lazy backend factory.
pub fn pci_unit_lazy(
    id: &str,
    kind: &'static str,
    host: String,
    factory: VirtioBackendFactory,
    bindings: VirtioPciBindings,
) -> RhetResult<Box<dyn Unit>> {
    Ok((ops()?.pci_unit_lazy)(id, kind, host, factory, bindings))
}

/// Build a virtio-pci function over `backend`.
pub fn pci_function(
    bdf: (u8, u8, u8),
    gsi: u32,
    backend: Box<dyn VirtioBackend>,
    guest_mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> RhetResult<Box<dyn PciFunction>> {
    (ops()?.pci_function)(bdf, gsi, backend, guest_mem, msi)
}

/// Build a virtio-pci function with device reset/stats hooks.
pub fn virtio_function(
    bdf: (u8, u8, u8),
    backend: Box<dyn VirtioBackend>,
    guest_mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> RhetResult<Box<dyn VirtioPciFunction>> {
    (ops()?.virtio_function)(bdf, backend, guest_mem, msi)
}

/// Build a virtio-iommu PCI function programming `program`.
pub fn iommu_function(
    bdf: (u8, u8, u8),
    gsi: u32,
    program: Arc<dyn IommuProgram>,
    guest_mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> RhetResult<Box<dyn PciFunction>> {
    (ops()?.iommu_function)(bdf, gsi, program, guest_mem, msi)
}
