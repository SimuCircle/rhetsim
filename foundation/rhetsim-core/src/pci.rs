//! Typed PCI function and slot-host contracts.
//!
//! Kept in the foundation core so components and platform orchestration share
//! one PCI slot endpoint contract without type-erased host downcasts.

use crate::error::RhetResult;
use crate::irq::MsiSender;
use std::sync::Arc;

/// A PCI function attached to the host bridge.
pub trait PciFunction: Send {
    /// PCI bus/device/function address of this function.
    fn bdf(&self) -> (u8, u8, u8);
    /// Read a configuration-space register.
    fn config_read(&mut self, offset: usize, size: usize) -> u32;
    /// Write a configuration-space register.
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
    /// Read from the function's BAR aperture.
    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool;
    /// Write to the function's BAR aperture.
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

/// Host-side operations used by a container-owned PCIe slot endpoint.
///
/// Implemented by the PCI root complex (`PciHost`). Keeping this a typed
/// foundation trait removes `dyn Any` downcasts from slot endpoints and lets
/// platform code pass the host through the container contract directly.
pub trait PciSlotHost: Send {
    /// Attach a function to a declared slot.
    fn bind_slot_function(
        &mut self,
        bdf: (u8, u8, u8),
        device: Box<dyn PciFunction>,
    ) -> RhetResult<()>;
    /// Detach a function from a declared slot before presence is removed.
    fn detach_slot_function(&mut self, bdf: (u8, u8, u8)) -> RhetResult<()>;
    /// Set physical presence of a declared slot.
    fn set_slot_presence(&mut self, bdf: (u8, u8, u8), present: bool) -> RhetResult<()>;
    /// Set power of a declared slot.
    fn set_slot_power(&mut self, bdf: (u8, u8, u8), on: bool) -> RhetResult<()>;
    /// Set the attention indicator of a declared slot.
    fn set_slot_attention(&mut self, bdf: (u8, u8, u8), asserted: bool) -> RhetResult<()>;
    /// Whether the declared slot currently has power applied.
    fn slot_power_on(&self, bdf: (u8, u8, u8)) -> Option<bool>;
    /// MSI sender adapter for a slot endpoint, optionally fixing the INTx line.
    fn endpoint_msi_sender_for(&self, fixed_irq: Option<u32>) -> Option<Arc<dyn MsiSender>>;
}
