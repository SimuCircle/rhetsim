//! Runtime binding from API helpers to the linked transport component.

use crate::iommu::IovaMap;
use crate::{RxKicker, VirtioBackend, VirtioPciFunction};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::irq::MsiSender;
use rhetsim_core::mem::GuestMem;
use rhetsim_core::unit::Unit;
use rhetsim_pci::PciFunction;
use std::sync::Arc;

/// Lazy backend factory evaluated with the host's RX kicker at realize time.
pub type VirtioBackendFactory =
    Box<dyn FnOnce(Arc<dyn RxKicker>) -> OmniResult<Box<dyn VirtioBackend>> + Send>;

pub type MmioUnitFactory =
    fn(&str, &'static str, u64, u64, Box<dyn VirtioBackend>) -> Box<dyn Unit>;
pub type PciUnitFactory =
    fn(&str, &'static str, String, Box<dyn VirtioBackend>, Option<String>) -> Box<dyn Unit>;
pub type PciUnitLazyFactory =
    fn(&str, &'static str, String, VirtioBackendFactory, Option<String>) -> Box<dyn Unit>;
pub type PciFunctionFactory = fn(
    (u8, u8, u8),
    u32,
    Box<dyn VirtioBackend>,
    Arc<dyn GuestMem>,
    Arc<dyn MsiSender>,
) -> OmniResult<Box<dyn PciFunction>>;
pub type IommuFunctionFactory = fn(
    (u8, u8, u8),
    u32,
    Arc<IovaMap>,
    Arc<dyn GuestMem>,
    Arc<dyn MsiSender>,
) -> OmniResult<Box<dyn PciFunction>>;
pub type VirtioFunctionFactory = fn(
    (u8, u8, u8),
    Box<dyn VirtioBackend>,
    Arc<dyn GuestMem>,
    Arc<dyn MsiSender>,
) -> OmniResult<Box<dyn VirtioPciFunction>>;

/// Functions supplied by the linked virtio transport component.
pub struct VirtioTransportOps {
    pub mmio_unit: MmioUnitFactory,
    pub pci_unit: PciUnitFactory,
    pub pci_unit_lazy: PciUnitLazyFactory,
    pub pci_function: PciFunctionFactory,
    pub iommu_function: IommuFunctionFactory,
    pub virtio_function: VirtioFunctionFactory,
}

/// Distributed slice populated by `register_virtio_transport!`.
#[linkme::distributed_slice]
pub static VIRTIO_TRANSPORT_PROVIDERS: [fn() -> &'static VirtioTransportOps] = [..];

fn ops() -> OmniResult<&'static VirtioTransportOps> {
    VIRTIO_TRANSPORT_PROVIDERS
        .iter()
        .next()
        .map(|factory| factory())
        .ok_or(OmniError::NotSupported(
            "no virtio transport component is linked into this build",
        ))
}

/// Build a modern virtio-mmio transport unit.
pub fn mmio_unit(
    id: &str,
    kind: &'static str,
    base: u64,
    size: u64,
    backend: Box<dyn VirtioBackend>,
) -> OmniResult<Box<dyn Unit>> {
    Ok((ops()?.mmio_unit)(id, kind, base, size, backend))
}

/// Build a virtio-pci function unit.
pub fn pci_unit(
    id: &str,
    kind: &'static str,
    host: String,
    backend: Box<dyn VirtioBackend>,
    iommu: Option<String>,
) -> OmniResult<Box<dyn Unit>> {
    Ok((ops()?.pci_unit)(id, kind, host, backend, iommu))
}

/// Build a virtio-pci function unit with a lazy backend factory.
pub fn pci_unit_lazy(
    id: &str,
    kind: &'static str,
    host: String,
    factory: VirtioBackendFactory,
    iommu: Option<String>,
) -> OmniResult<Box<dyn Unit>> {
    Ok((ops()?.pci_unit_lazy)(id, kind, host, factory, iommu))
}

/// Build a virtio-pci function over `backend`.
pub fn pci_function(
    bdf: (u8, u8, u8),
    gsi: u32,
    backend: Box<dyn VirtioBackend>,
    guest_mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> OmniResult<Box<dyn PciFunction>> {
    (ops()?.pci_function)(bdf, gsi, backend, guest_mem, msi)
}

/// Build a virtio-iommu PCI function over `map`.
/// Build a virtio-pci function with device reset/stats hooks.
pub fn virtio_function(
    bdf: (u8, u8, u8),
    backend: Box<dyn VirtioBackend>,
    guest_mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> OmniResult<Box<dyn VirtioPciFunction>> {
    (ops()?.virtio_function)(bdf, backend, guest_mem, msi)
}

/// Build a virtio-iommu PCI function over `map`.
pub fn iommu_function(
    bdf: (u8, u8, u8),
    gsi: u32,
    map: Arc<IovaMap>,
    guest_mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
) -> OmniResult<Box<dyn PciFunction>> {
    (ops()?.iommu_function)(bdf, gsi, map, guest_mem, msi)
}
