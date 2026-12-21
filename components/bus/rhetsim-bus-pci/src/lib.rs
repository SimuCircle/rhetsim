//! PCIe bus — PCI host bridge component class and ECAM/MMIO windows.
//!
//! The host bridge, root ports and PCI function routing live in
//! `rhetsim_pci`; this crate provides the manifest-facing component class
//! (`rhetsim-bus-pci`) and its typed configuration.

pub mod class;
mod system_desc;

pub use class::{
    pci_host_class, PciHostConfig, PciHostUnit, DEFAULT_ECAM_BASE, DEFAULT_ECAM_SIZE,
    DEFAULT_MMIO_BASE, DEFAULT_MMIO_SIZE,
};
pub use rhetsim_pci::{
    GuestSlotAction, GuestSlotRequest, IrqSinkMsiSender, PciConfig, PciEcamTarget, PciFunction,
    PciHost, PciMmioTarget, PciSlotState, ECAM_BASE, ECAM_BUSES, ECAM_SIZE, MAX_ROOT_PORTS,
    MAX_VFS, ROOT_PORT_DEVICES, ROOT_PORT_GSI_BASE,
};
