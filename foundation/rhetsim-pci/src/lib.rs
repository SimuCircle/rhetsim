//! PCI host bridge and PCIe endpoint infrastructure.
//!
//! The host bridge exposes up to eight PCIe root ports at `00:1c.0`-`00:1c.7`.
//! Each root port is a type-1 function with a PCIe capability and a single
//! secondary bus; endpoints attach behind them (`01:00.0`, `02:00.0`, ...).
//! Bus 0 also carries the host bridge itself (`00:00.0`). Configuration space
//! is reachable through both the legacy CF8/CFC ports and the ECAM window.
//!
//! Device models (virtio-pci etc.) implement [`PciFunction`]; the root ports
//! route config and MMIO accesses to the endpoint stored behind each port.

mod config;
mod host;
pub mod msix;
mod slot;

pub use config::{PciConfig, MAX_VFS};
pub use host::{
    find_any_pci_host, find_pci_host, pci_host_service_key, publish_pci_host, PciEcamTarget,
    PciHost, PciHostWindows, PciMmioTarget, DEFAULT_ECAM_BASE, DEFAULT_ECAM_SIZE,
    DEFAULT_MMIO_BASE, DEFAULT_MMIO_SIZE, ECAM_BASE, ECAM_BUSES, ECAM_SIZE, MAX_ROOT_PORTS,
    ROOT_PORT_DEFAULT_INTX_IRQ_BASE, ROOT_PORT_DEVICES, ROOT_PORT_GSI_BASE, ROOT_PORT_INTX_LINES,
};
pub use msix::{MsixEntry, MsixTable};
pub use slot::{GuestSlotAction, GuestSlotRequest, IrqSinkMsiSender, PciSlotState};

pub use rhetsim_core::pci::{PciFunction, PciSlotHost};
