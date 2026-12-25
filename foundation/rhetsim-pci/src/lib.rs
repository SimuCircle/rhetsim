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

/// A PCI function attached to the host bridge.
pub trait PciFunction: Send {
    fn bdf(&self) -> (u8, u8, u8);
    fn config_read(&mut self, offset: usize, size: usize) -> u32;
    fn config_write(&mut self, offset: usize, size: usize, value: u32);
    /// Current BAR0 `(base, size)`, or None while unmapped.
    fn bar0(&self) -> Option<(u64, u64)>;
    /// Whether BAR0 is a 64-bit memory BAR (BAR0 + BAR1).
    fn bar0_is_64(&self) -> bool {
        false
    }
    /// Clear BAR0 assignment after an out-of-window write is rejected.
    fn clear_bar0(&mut self) {
        self.config_write(0x10, 4, 0);
        self.config_write(0x14, 4, 0);
    }
    /// Clear the PF-assigned SR-IOV VF BAR0 aperture.
    fn clear_sriov_vf_bar0(&mut self) {}
    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool;
    fn mmio_write(&mut self, offset: u64, data: &[u8]) -> bool;
    /// Poll a device that can receive host-side data (virtio-net RX).
    fn poll_rx(&mut self) {}

    /// BDF of the SR-IOV VF at `index`, when VFs are enabled.
    fn sriov_vf_bdf(&self, _index: usize) -> Option<(u8, u8, u8)> {
        None
    }

    /// Read a VF's configuration space (a PF-owned view).
    fn sriov_vf_config_read(&mut self, _index: usize, _offset: usize, _size: usize) -> u32 {
        0xffff_ffff
    }

    /// Write a VF's configuration space (a PF-owned view).
    fn sriov_vf_config_write(&mut self, _index: usize, _offset: usize, _size: usize, _value: u32) {}

    /// BAR0 aperture `(base, size)` of VF `index`, when its VF BAR is
    /// assigned and the VF is visible. The host bridge routes accesses in
    /// this range to [`Self::sriov_vf_mmio_read`]/[`Self::sriov_vf_mmio_write`].
    fn sriov_vf_bar0(&self, _index: usize) -> Option<(u64, u64)> {
        None
    }

    /// MMIO access to a VF's BAR0, with the offset relative to its aperture.
    fn sriov_vf_mmio_read(&mut self, _index: usize, _offset: u64, _data: &mut [u8]) -> bool {
        false
    }

    /// MMIO access to a VF's BAR0, with the offset relative to its aperture.
    fn sriov_vf_mmio_write(&mut self, _index: usize, _offset: u64, _data: &[u8]) -> bool {
        false
    }
}
