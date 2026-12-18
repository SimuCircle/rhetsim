//! Legacy PCI host bridge (0xCF8/0xCFC configuration access) with a minimal
//! PCIe root complex.
//!
//! The host bridge exposes up to eight PCIe root ports at `00:1c.0`-`00:1c.7`.
//! Each root port is a type-1 function with a PCIe capability and a single
//! secondary bus; endpoints attach behind them (`01:00.0`, `02:00.0`, ...).
//! Bus 0 also carries the host bridge itself (`00:00.0`). Configuration space
//! is reachable through both the legacy CF8/CFC ports and the ECAM window.
//!
//! Device models (virtio-pci etc.) implement [`PciFunction`]; the root ports
//! route config and MMIO accesses to the endpoint stored behind each port.

use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::irq::{IrqSink, MsiDesc, MsiSender};
use rhetsim_core::service::SharedServices;
use rhetsim_core::sync::MutexExt;
use std::sync::{Arc, Mutex};

/// Base address of the PCIe ECAM region (bus 0 configuration space).
pub const ECAM_BASE: u64 = 0xE000_0000;
/// Number of 1 MiB ECAM bus windows implemented.
pub const ECAM_BUSES: u64 = 16;
/// Size of the ECAM region in bytes.
pub const ECAM_SIZE: u64 = ECAM_BUSES << 20;

/// Device numbers of the root ports on bus 0. Each is a multiple of four so
/// an endpoint's INTA# swizzles to the root port's INTA#.
pub const ROOT_PORT_DEVICES: [u8; 7] = [0x04, 0x08, 0x0c, 0x10, 0x14, 0x18, 0x1c];
/// Maximum number of root ports (and therefore endpoints).
pub const MAX_ROOT_PORTS: usize = ROOT_PORT_DEVICES.len();
/// First GSI used for root-port INTx routing (matches the DSDT `_PRT`).
pub const ROOT_PORT_GSI_BASE: u8 = 16;
const ROOT_PORT_FIRST_BUS: u8 = 1;

// PCIe capability offsets (relative to the capability at config 0x40).
const PCIE_CAP: usize = 0x40;
const PCIE_SLTCAP: usize = PCIE_CAP + 0x14;
const PCIE_SLTCTL: usize = PCIE_CAP + 0x18;
const PCIE_SLTSTA: usize = PCIE_CAP + 0x1a;

// Slot Capabilities advertised by a declared hotplug slot. NCCS means the
// port does not issue command-completed events; state changes are visible
// immediately in Slot Status.
const SLTCAP_ATTN_IND: u32 = 0x0000_0008;
const SLTCAP_PWR_IND: u32 = 0x0000_0010;
const SLTCAP_HOTPLUG_SURPRISE: u32 = 0x0000_0020;
const SLTCAP_HOTPLUG_CAPABLE: u32 = 0x0000_0040;
const SLTCAP_POWER_CONTROLLER: u32 = 0x0000_0002;
const SLTCAP_NO_COMMAND_COMPLETED: u32 = 0x0004_0000;

// Slot Control.
const SLTCTL_PDCE: u16 = 0x0008;
const SLTCTL_HPIE: u16 = 0x0020;
const SLTCTL_AIC: u16 = 0x00c0;
const SLTCTL_ATTN_IND_ON: u16 = 0x0040;
const SLTCTL_PIC: u16 = 0x0300;
const SLTCTL_PWR_IND_ON: u16 = 0x0100;
const SLTCTL_PWR_IND_OFF: u16 = 0x0300;
const SLTCTL_PCC: u16 = 0x0400;
const SLTCTL_DLLSCE: u16 = 0x1000;
const SLTCTL_ENABLE_MASK: u16 = 0x7fff & !(SLTCTL_AIC | SLTCTL_PIC | SLTCTL_PCC);

// Slot Status.
const SLTSTA_PDC: u16 = 0x0008;
const SLTSTA_PDS: u16 = 0x0040;
const SLTSTA_DLLSC: u16 = 0x0100;

/// Maximum VFs modeled per PF (the P1 scope is 1–4).
pub const MAX_VFS: usize = 4;
/// PCIe extended configuration space size.
const CONFIG_SPACE_SIZE: usize = 4096;
/// Offset of the SR-IOV extended capability in config space.
const SRIOV_CAP_OFFSET: usize = 0x100;
const SRIOV_CAP_ID: u16 = 0x0010;
const SRIOV_CTRL: usize = SRIOV_CAP_OFFSET + 0x08;
const SRIOV_NUM_VFS: usize = SRIOV_CAP_OFFSET + 0x10;
const SRIOV_SYSTEM_PAGE_SIZE: usize = SRIOV_CAP_OFFSET + 0x20;
const SRIOV_VF_BAR0: usize = SRIOV_CAP_OFFSET + 0x24;

/// Service key for a machine host's shared [`PciHost`].
pub fn pci_host_service_key(host_id: &str) -> String {
    format!("pci.host:{host_id}")
}

/// Publish a shared PCI host instance for the machine core named `host_id`.
pub fn publish_pci_host(
    services: &SharedServices,
    host_id: &str,
    host: Arc<Mutex<PciHost>>,
) -> OmniResult<()> {
    services.replace(
        pci_host_service_key(host_id),
        host as Arc<dyn std::any::Any + Send + Sync>,
    )
}

/// Find the PCI host published for `host_id`.
pub fn find_pci_host(services: &SharedServices, host_id: &str) -> Option<Arc<Mutex<PciHost>>> {
    services.get_typed::<Mutex<PciHost>>(&pci_host_service_key(host_id))
}

/// Find any published PCI host (used when a machine core omits an explicit link).
pub fn find_any_pci_host(services: &SharedServices) -> Option<Arc<Mutex<PciHost>>> {
    for key in services.keys() {
        if key.starts_with("pci.host:") {
            if let Some(host) = services.get_typed::<Mutex<PciHost>>(&key) {
                return Some(host);
            }
        }
    }
    None
}

/// A PCI function attached to the host bridge.
pub trait PciFunction: Send {
    fn bdf(&self) -> (u8, u8, u8);
    fn config_read(&mut self, offset: usize, size: usize) -> u32;
    fn config_write(&mut self, offset: usize, size: usize, value: u32);
    /// Current BAR0 `(base, size)`, or None while unmapped.
    fn bar0(&self) -> Option<(u64, u64)>;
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

/// SR-IOV state for one PF.
struct SriovState {
    pf_bdf: (u8, u8, u8),
    initial_vfs: u16,
    num_vfs: u16,
    vf_device_id: u16,
    vf_offset: u16,
    vf_stride: u16,
    vf_bar0_size: u32,
    vf_bar0_probing: bool,
    /// Per-VF type-0 config image (256 bytes each).
    vf_config: [[u8; 256]; MAX_VFS],
}

impl SriovState {
    fn control(&self, data: &[u8; CONFIG_SPACE_SIZE]) -> u16 {
        u16::from_le_bytes([data[SRIOV_CTRL], data[SRIOV_CTRL + 1]])
    }

    /// Number of VFs currently visible to the bus.
    fn enabled_vfs(&self, data: &[u8; CONFIG_SPACE_SIZE]) -> u16 {
        if self.control(data) & 1 != 0 {
            self.num_vfs
        } else {
            0
        }
    }

    fn vf_bar0_base(&self, data: &[u8; CONFIG_SPACE_SIZE]) -> u64 {
        if self.vf_bar0_probing {
            return 0;
        }
        let size_mask = self.vf_bar0_size.saturating_sub(1);
        u64::from(
            u32::from_le_bytes([
                data[SRIOV_VF_BAR0],
                data[SRIOV_VF_BAR0 + 1],
                data[SRIOV_VF_BAR0 + 2],
                data[SRIOV_VF_BAR0 + 3],
            ]) & !size_mask
                & !0xf,
        )
    }

    fn vf_bar0(&self, data: &[u8; CONFIG_SPACE_SIZE], index: usize) -> u32 {
        if self.vf_bar0_probing {
            let mask = !(self.vf_bar0_size.saturating_sub(1)) & 0xffff_fff0;
            return mask;
        }
        let base = self.vf_bar0_base(data) + index as u64 * u64::from(self.vf_bar0_size);
        base as u32
    }

    fn vf_bdf(&self, data: &[u8; CONFIG_SPACE_SIZE], index: usize) -> Option<(u8, u8, u8)> {
        if index >= self.enabled_vfs(data) as usize {
            return None;
        }
        self.vf_bdf_for(index)
    }

    /// BDF computed from the SR-IOV offset/stride layout, without requiring
    /// VF Enable (used to build per-VF device models at construction time).
    fn vf_bdf_for(&self, index: usize) -> Option<(u8, u8, u8)> {
        let rid = (u16::from(self.pf_bdf.0) << 8)
            | (u16::from(self.pf_bdf.1) << 3)
            | u16::from(self.pf_bdf.2);
        let vf_rid = rid
            .checked_add(self.vf_offset)?
            .checked_add((index as u16).checked_mul(self.vf_stride)?)?;
        Some((
            (vf_rid >> 8) as u8,
            ((vf_rid >> 3) & 0x1f) as u8,
            (vf_rid & 0x7) as u8,
        ))
    }

    fn vf_read(
        &self,
        data: &[u8; CONFIG_SPACE_SIZE],
        index: usize,
        offset: usize,
        size: usize,
    ) -> u32 {
        if index >= self.enabled_vfs(data) as usize {
            return 0xffff_ffff;
        }
        if (0x10..0x14).contains(&offset) {
            return self.vf_bar0(data, index);
        }
        let mut value = 0u32;
        for byte in 0..size.min(4) {
            let position = offset + byte;
            let byte_value = self.vf_config[index].get(position).copied().unwrap_or(0);
            value |= u32::from(byte_value) << (8 * byte);
        }
        value
    }

    /// Returns true when the write triggered a function-level reset.
    fn vf_write(&mut self, index: usize, offset: usize, size: usize, value: u32) -> bool {
        if index >= MAX_VFS {
            return false;
        }
        // Device Control is at PCIe capability + 0x08; FLR is bit 15.
        if offset <= 0x59 && offset + size > 0x58 {
            let mut device_control =
                u16::from_le_bytes([self.vf_config[index][0x58], self.vf_config[index][0x59]]);
            for byte in 0..size.min(4) {
                let position = offset + byte;
                if (0x58..0x5a).contains(&position) {
                    let shift = 8 * (position - 0x58);
                    device_control = (device_control & !(0xff << shift))
                        | ((((value >> (8 * byte)) & 0xff) as u16) << shift);
                }
            }
            if device_control & 0x8000 != 0 {
                device_control &= !0x8000;
                self.vf_config[index][0x58..0x5a].copy_from_slice(&device_control.to_le_bytes());
                // FLR clears the command register (memory/IO enable).
                self.vf_config[index][0x04..0x06].copy_from_slice(&0u16.to_le_bytes());
                return true;
            }
        }
        for byte in 0..size.min(4) {
            let position = offset + byte;
            let writable = matches!(position, 0x04..=0x05 | 0x3c | 0x40..=0xbf);
            if writable {
                self.vf_config[index][position] = ((value >> (8 * byte)) & 0xff) as u8;
            }
        }
        false
    }
}

/// A 4 KiB type-0 configuration space with one memory BAR0 and optional
/// SR-IOV extended capability.
pub struct PciConfig {
    data: [u8; CONFIG_SPACE_SIZE],
    bar0_size: u32,
    bar0_64: bool,
    bar0_probing: bool,
    bar1_probing: bool,
    sriov: Option<SriovState>,
    pcie_cap: Option<usize>,
    flr_pending: bool,
}

impl PciConfig {
    /// Create a type-0 function with a 32-bit BAR0. `class_code` is the
    /// 24-bit class word with the programming interface in its low byte (as
    /// in config space).
    pub fn new(
        vendor_id: u16,
        device_id: u16,
        revision: u8,
        class_code: u32,
        bar0_size: u32,
    ) -> Self {
        Self::with_bar(vendor_id, device_id, revision, class_code, bar0_size, false)
    }

    /// Create a type-0 function with a 64-bit memory BAR0 (BAR0 + BAR1).
    pub fn new_64(
        vendor_id: u16,
        device_id: u16,
        revision: u8,
        class_code: u32,
        bar0_size: u32,
    ) -> Self {
        Self::with_bar(vendor_id, device_id, revision, class_code, bar0_size, true)
    }

    fn with_bar(
        vendor_id: u16,
        device_id: u16,
        revision: u8,
        class_code: u32,
        bar0_size: u32,
        bar0_64: bool,
    ) -> Self {
        let mut data = [0u8; CONFIG_SPACE_SIZE];
        data[0x00..0x02].copy_from_slice(&vendor_id.to_le_bytes());
        data[0x02..0x04].copy_from_slice(&device_id.to_le_bytes());
        data[0x08] = revision;
        data[0x09..0x0c].copy_from_slice(&class_code.to_le_bytes()[..3]);
        data[0x0e] = 0; // header type 0
        data[0x3d] = 0; // no INTx pin; MSI-X only
        let type_bits = if bar0_64 { 0xCu32 } else { 0 };
        data[0x10..0x14].copy_from_slice(&type_bits.to_le_bytes());
        Self {
            data,
            bar0_size,
            bar0_64,
            bar0_probing: false,
            bar1_probing: false,
            sriov: None,
            pcie_cap: None,
            flr_pending: false,
        }
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Reset guest-visible command/BAR state when slot power is cycled.
    ///
    /// BAR type bits stay intact so the next enumeration sees the same BAR
    /// layout, while assigned addresses and memory/IO enables are cleared.
    pub fn reset_for_slot(&mut self) {
        self.data[0x04..0x06].fill(0);
        let type_bits = if self.bar0_64 { 0xCu32 } else { 0 };
        self.data[0x10..0x14].copy_from_slice(&type_bits.to_le_bytes());
        self.data[0x14..0x18].fill(0);
        self.bar0_probing = false;
        self.bar1_probing = false;
        self.flr_pending = false;
    }

    /// Mark a type-0 function as part of a multifunction device.
    pub fn set_multifunction(&mut self) {
        self.data[0x0e] |= 0x80;
    }

    pub fn bar0_base(&self) -> u64 {
        if self.bar0_size == 0 || self.bar0_probing {
            return 0;
        }
        let size_mask = self.bar0_size - 1;
        let low = (self.read_u32(0x10) & !size_mask & !0xf) as u64;
        let high = if self.bar0_64 {
            (self.read_u32(0x14) as u64) << 32
        } else {
            0
        };
        low | high
    }

    pub fn msix_control(&self) -> u16 {
        u16::from_le_bytes([self.data[0x42], self.data[0x43]])
    }

    /// Whether MSI-X is enabled and not globally masked.
    pub fn msix_enabled(&self) -> bool {
        self.msix_control() & 0x8000 != 0 && self.msix_control() & 0x4000 == 0
    }

    pub fn read(&self, offset: usize, size: usize) -> u32 {
        let mut value = 0u32;
        for index in 0..size.min(4) {
            let position = offset + index;
            let byte = if (0x10..0x14).contains(&position) && self.bar0_probing {
                let mask = self.bar0_mask();
                ((mask >> (8 * (position - 0x10))) & 0xff) as u8
            } else if (0x14..0x18).contains(&position) && self.bar0_64 && self.bar1_probing {
                0
            } else if let Some(sriov) = &self.sriov {
                if sriov.vf_bar0_probing && (SRIOV_VF_BAR0..SRIOV_VF_BAR0 + 4).contains(&position) {
                    let mask = sriov.vf_bar0(&self.data, 0);
                    ((mask >> (8 * (position - SRIOV_VF_BAR0))) & 0xff) as u8
                } else {
                    // Unimplemented config bytes (including extended config
                    // space beyond a capability) read as zero so firmware
                    // does not treat them as a new capability.
                    self.data.get(position).copied().unwrap_or(0)
                }
            } else {
                // Unimplemented config bytes (including the extended config
                // space beyond 256 bytes) read as zero. Returning all-ones
                // makes firmware treat 0xffff as an extended capability and
                // fail while walking the list.
                self.data.get(position).copied().unwrap_or(0)
            };
            value |= (byte as u32) << (8 * index);
        }
        value
    }

    pub fn write(&mut self, offset: usize, size: usize, value: u32) {
        if self.sriov.is_some() && Self::overlaps(offset, size, SRIOV_CAP_OFFSET, 0x40) {
            self.sriov_write(offset, size, value);
            return;
        }
        if offset == 0x10 && size == 4 {
            if value == 0xffff_ffff {
                self.bar0_probing = true;
            } else {
                self.bar0_probing = false;
                let size_mask = self.bar0_size.saturating_sub(1);
                let base = value & !size_mask & !0xf;
                let type_bits = if self.bar0_64 { 0xCu32 } else { 0 };
                self.data[0x10..0x14].copy_from_slice(&(base | type_bits).to_le_bytes());
            }
            return;
        }
        if offset == 0x14 && size == 4 && self.bar0_64 {
            if value == 0xffff_ffff {
                self.bar1_probing = true;
            } else {
                self.bar1_probing = false;
                self.data[0x14..0x18].copy_from_slice(&value.to_le_bytes());
            }
            return;
        }
        // BAR1-5 and the read-only identification fields are ignored.
        if (0x18..0x28).contains(&offset) {
            return;
        }
        for index in 0..size.min(4) {
            let byte_offset = offset + index;
            if Self::is_writable(byte_offset) {
                self.data[byte_offset] = ((value >> (8 * index)) & 0xff) as u8;
            }
        }
        // Function-level reset: Device Control bit 15 self-clears and arms
        // the latch; the command register (memory/IO enable) is cleared as
        // observed by the guest.
        if let Some(cap) = self.pcie_cap {
            let control = cap + 0x08;
            if Self::overlaps(offset, size, control, 2) {
                let mut device_control =
                    u16::from_le_bytes([self.data[control], self.data[control + 1]]);
                if device_control & 0x8000 != 0 {
                    device_control &= !0x8000;
                    self.data[control..control + 2].copy_from_slice(&device_control.to_le_bytes());
                    self.data[0x04..0x06].copy_from_slice(&0u16.to_le_bytes());
                    self.flr_pending = true;
                }
            }
        }
    }

    fn bar0_mask(&self) -> u32 {
        if self.bar0_size == 0 {
            0
        } else {
            let mask = !(self.bar0_size - 1) & 0xffff_fff0;
            if self.bar0_64 {
                mask | 0xC
            } else {
                mask
            }
        }
    }

    fn read_u32(&self, offset: usize) -> u32 {
        u32::from_le_bytes([
            self.data[offset],
            self.data[offset + 1],
            self.data[offset + 2],
            self.data[offset + 3],
        ])
    }

    fn is_writable(offset: usize) -> bool {
        matches!(offset, 0x04..=0x05 | 0x3c | 0x40..=0xbf)
    }

    /// Advertise and latch function-level reset (FLR).
    ///
    /// `cap_offset` is the standard PCIe capability; Device Control lives at
    /// `cap_offset + 0x08`. The FLR capability bit (Device Capabilities bit
    /// 28) is set here and a guest write of Device Control bit 15 sets the
    /// [`PciConfig::take_flr`] latch after self-clearing.
    pub fn enable_flr(&mut self, cap_offset: usize) -> OmniResult<()> {
        if cap_offset + 0x10 > CONFIG_SPACE_SIZE || self.data[cap_offset] != 0x10 {
            return Err(OmniError::InvalidConfig(format!(
                "no PCIe capability at {cap_offset:#x} for FLR"
            )));
        }
        let capabilities = u32::from_le_bytes([
            self.data[cap_offset + 4],
            self.data[cap_offset + 5],
            self.data[cap_offset + 6],
            self.data[cap_offset + 7],
        ]);
        self.data[cap_offset + 4..cap_offset + 8]
            .copy_from_slice(&(capabilities | (1 << 28)).to_le_bytes());
        self.pcie_cap = Some(cap_offset);
        Ok(())
    }

    /// Whether a function-level reset is pending.
    pub fn flr_pending(&self) -> bool {
        self.flr_pending
    }

    /// Take the pending FLR latch.
    pub fn take_flr(&mut self) -> bool {
        std::mem::take(&mut self.flr_pending)
    }

    /// Enable an SR-IOV extended capability with up to [`MAX_VFS`] VFs.
    ///
    /// VFs are exposed at `PF RID + VF Offset + index * VF Stride` while the
    /// VF Enable bit is set and `index < NumVFs`.
    pub fn enable_sriov(
        &mut self,
        pf_bdf: (u8, u8, u8),
        initial_vfs: u16,
        vf_device_id: u16,
        vf_bar0_size: u32,
    ) -> OmniResult<()> {
        self.enable_sriov_with_layout(pf_bdf, initial_vfs, vf_device_id, vf_bar0_size, 1, 1)
    }

    /// Enable SR-IOV with an explicit VF RID layout.
    ///
    /// VFs live at `PF RID + vf_offset + index * vf_stride`; a multifunction
    /// PF with other functions uses an offset that skips them.
    pub fn enable_sriov_with_layout(
        &mut self,
        pf_bdf: (u8, u8, u8),
        initial_vfs: u16,
        vf_device_id: u16,
        vf_bar0_size: u32,
        vf_offset: u16,
        vf_stride: u16,
    ) -> OmniResult<()> {
        let initial_vfs = initial_vfs.min(MAX_VFS as u16);
        if initial_vfs == 0 {
            return Err(OmniError::InvalidConfig(
                "SR-IOV requires at least one VF".to_string(),
            ));
        }
        if vf_bar0_size < 0x1000 || !vf_bar0_size.is_power_of_two() {
            return Err(OmniError::InvalidConfig(format!(
                "invalid VF BAR0 size {vf_bar0_size:#x} (power of two, >= 0x1000)"
            )));
        }
        if vf_offset == 0 || vf_stride == 0 {
            return Err(OmniError::InvalidConfig(
                "SR-IOV VF offset and stride must be non-zero".to_string(),
            ));
        }
        let base = SRIOV_CAP_OFFSET;
        self.data[base..base + 0x40].fill(0);
        let header = u32::from(SRIOV_CAP_ID) | (1 << 16); // version 1, next 0
        self.data[base..base + 4].copy_from_slice(&header.to_le_bytes());
        self.data[base + 0x0c..base + 0x0e].copy_from_slice(&initial_vfs.to_le_bytes());
        self.data[base + 0x0e..base + 0x10].copy_from_slice(&initial_vfs.to_le_bytes());
        // Function Dependency Link stays 0 (the PF itself).
        self.data[base + 0x14..base + 0x16].copy_from_slice(&vf_offset.to_le_bytes());
        self.data[base + 0x16..base + 0x18].copy_from_slice(&vf_stride.to_le_bytes());
        self.data[base + 0x1a..base + 0x1c].copy_from_slice(&vf_device_id.to_le_bytes());
        // System Page Size is writable; Supported Page Size must advertise at
        // least 4 KiB or Linux's sriov_init() fails with -EIO.
        self.data[base + 0x1c..base + 0x20].copy_from_slice(&0x1000u32.to_le_bytes());
        self.data[base + 0x20..base + 0x24].copy_from_slice(&0x1000u32.to_le_bytes());
        // Advertise FLR support in the PCIe Device Capabilities when the
        // standard PCIe capability is present at 0x50.
        if self.data[0x50] == 0x10 {
            let dc = u32::from_le_bytes([
                self.data[0x54],
                self.data[0x55],
                self.data[0x56],
                self.data[0x57],
            ]);
            self.data[0x54..0x58].copy_from_slice(&(dc | (1 << 28)).to_le_bytes());
            self.pcie_cap = Some(0x50);
        }
        let mut vf_config = [[0u8; 256]; MAX_VFS];
        for vf in &mut vf_config {
            vf.copy_from_slice(&self.data[..256]);
            vf[0x02..0x04].copy_from_slice(&vf_device_id.to_le_bytes());
            vf[0x04..0x06].copy_from_slice(&0u16.to_le_bytes());
            vf[0x0e] = 0; // VFs are single-function Type 0 headers
            vf[0x10..0x14].fill(0);
        }
        self.sriov = Some(SriovState {
            pf_bdf,
            initial_vfs,
            num_vfs: 0,
            vf_device_id,
            vf_offset,
            vf_stride,
            vf_bar0_size,
            vf_bar0_probing: false,
            vf_config,
        });
        Ok(())
    }

    /// Number of VFs currently visible (VF Enable + NumVFs).
    pub fn sriov_enabled_vfs(&self) -> u16 {
        self.sriov
            .as_ref()
            .map_or(0, |sriov| sriov.enabled_vfs(&self.data))
    }

    /// Programmed NumVFs (visible only while VF Enable is set).
    pub fn sriov_num_vfs(&self) -> u16 {
        self.sriov.as_ref().map_or(0, |sriov| sriov.num_vfs)
    }

    /// VF device ID advertised by the SR-IOV capability.
    pub fn sriov_vf_device_id(&self) -> Option<u16> {
        self.sriov.as_ref().map(|sriov| sriov.vf_device_id)
    }

    /// BDF of a visible VF.
    pub fn sriov_vf_bdf(&self, index: usize) -> Option<(u8, u8, u8)> {
        self.sriov.as_ref()?.vf_bdf(&self.data, index)
    }

    /// BDF of VF `index` from the enabled SR-IOV layout, even while VF
    /// Enable is still clear.
    pub fn sriov_vf_layout_bdf(&self, index: usize) -> Option<(u8, u8, u8)> {
        let sriov = self.sriov.as_ref()?;
        if index >= sriov.initial_vfs as usize {
            return None;
        }
        sriov.vf_bdf_for(index)
    }

    /// BAR0 aperture `(base, size)` assigned to a visible VF.
    ///
    /// The guest sizes the PF's VF BAR resource once (a `vf_bar0_size` window
    /// per VF) and assigns the base; each VF's aperture starts at
    /// `base + index * vf_bar0_size`. `None` until VF Enable is set and the
    /// guest has assigned the base.
    pub fn sriov_vf_bar0_aperture(&self, index: usize) -> Option<(u64, u64)> {
        let sriov = self.sriov.as_ref()?;
        if index >= sriov.enabled_vfs(&self.data) as usize || sriov.vf_bar0_probing {
            return None;
        }
        let base = sriov.vf_bar0_base(&self.data);
        if base == 0 {
            return None;
        }
        let size = u64::from(sriov.vf_bar0_size);
        Some((base + index as u64 * size, size))
    }

    /// Read a VF's type-0 config space.
    pub fn sriov_vf_config_read(&self, index: usize, offset: usize, size: usize) -> u32 {
        self.sriov.as_ref().map_or(0xffff_ffff, |sriov| {
            sriov.vf_read(&self.data, index, offset, size)
        })
    }

    /// Write a VF's type-0 config space. Returns true on FLR.
    pub fn sriov_vf_config_write(
        &mut self,
        index: usize,
        offset: usize,
        size: usize,
        value: u32,
    ) -> bool {
        self.sriov
            .as_mut()
            .is_some_and(|sriov| sriov.vf_write(index, offset, size, value))
    }

    /// Programmatically reset a VF's config state (FLR).
    pub fn sriov_vf_flr(&mut self, index: usize) {
        if let Some(sriov) = &mut self.sriov {
            if index < MAX_VFS {
                sriov.vf_config[index][0x04..0x06].fill(0);
            }
        }
    }

    fn overlaps(a: usize, alen: usize, b: usize, blen: usize) -> bool {
        a < b + blen && b < a + alen
    }

    fn sriov_write(&mut self, offset: usize, size: usize, value: u32) {
        let Some(sriov) = &mut self.sriov else {
            return;
        };
        if Self::overlaps(offset, size, SRIOV_CTRL, 2) {
            let current =
                u16::from_le_bytes([self.data[SRIOV_CTRL], self.data[SRIOV_CTRL + 1]]) as u32;
            let merged = Self::merge_bytes(current, SRIOV_CTRL, offset, size, value);
            // VF Enable (bit 0) and VF MSE (bit 3) are the only writable bits.
            let control = (merged & ((1 << 0) | (1 << 3))) as u16;
            self.data[SRIOV_CTRL..SRIOV_CTRL + 2].copy_from_slice(&control.to_le_bytes());
        } else if Self::overlaps(offset, size, SRIOV_NUM_VFS, 2) {
            let current =
                u16::from_le_bytes([self.data[SRIOV_NUM_VFS], self.data[SRIOV_NUM_VFS + 1]]) as u32;
            let merged = Self::merge_bytes(current, SRIOV_NUM_VFS, offset, size, value);
            let num_vfs = (merged as u16).min(sriov.initial_vfs);
            sriov.num_vfs = num_vfs;
            self.data[SRIOV_NUM_VFS..SRIOV_NUM_VFS + 2].copy_from_slice(&num_vfs.to_le_bytes());
        } else if Self::overlaps(offset, size, SRIOV_SYSTEM_PAGE_SIZE, 4) {
            for byte in 0..size.min(4) {
                let position = offset + byte;
                if (SRIOV_SYSTEM_PAGE_SIZE..SRIOV_SYSTEM_PAGE_SIZE + 4).contains(&position) {
                    self.data[position] = ((value >> (8 * byte)) & 0xff) as u8;
                }
            }
        } else if Self::overlaps(offset, size, SRIOV_VF_BAR0, 4) {
            if size == 4 && value == 0xffff_ffff {
                sriov.vf_bar0_probing = true;
            } else if size == 4 {
                sriov.vf_bar0_probing = false;
                let size_mask = sriov.vf_bar0_size.saturating_sub(1);
                let base = value & !size_mask & !0xf;
                self.data[SRIOV_VF_BAR0..SRIOV_VF_BAR0 + 4].copy_from_slice(&base.to_le_bytes());
            }
        }
        // VF BAR1-5, InitialVFs, TotalVFs, VF Device ID, offset/stride and
        // migration state are read-only in this model.
    }

    fn merge_bytes(current: u32, base: usize, offset: usize, size: usize, value: u32) -> u32 {
        let mut merged = current;
        for byte in 0..size.min(4) {
            let position = offset + byte;
            if (base..base + 4).contains(&position) {
                let shift = 8 * (position - base);
                merged = (merged & !(0xff << shift)) | (((value >> (8 * byte)) & 0xff) << shift);
            }
        }
        merged
    }
}

/// Guest-visible state of a declared root-port hotplug slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciSlotState {
    /// Whether the slot was declared through [`PciHost::declare_slot`].
    pub declared: bool,
    /// Physical presence state.
    pub present: bool,
    /// Whether the slot is powered and its function config/BAR is visible.
    pub power_on: bool,
    /// Attention indicator state.
    pub attention: bool,
    /// Fixed MMIO window `(base, size)`, when declared.
    pub window: Option<(u64, u64)>,
    /// Whether guest-initiated power/attention writes are accepted.
    pub guest_requests: bool,
}

/// Mediated request produced by a guest write to Slot Control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestSlotAction {
    /// Guest requested slot power on.
    PowerOn,
    /// Guest requested slot power off.
    PowerOff,
    /// Guest requested an attention indicator state.
    Attention {
        /// Desired indicator state.
        asserted: bool,
    },
}

/// Guest request paired with the target endpoint BDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestSlotRequest {
    /// Endpoint BDF of the slot.
    pub bdf: (u8, u8, u8),
    /// Requested action.
    pub action: GuestSlotAction,
}

/// Routes legacy endpoint INTx line operations to an [`IrqSink`].
pub struct IrqSinkMsiSender {
    sink: std::sync::Arc<dyn IrqSink>,
    fixed_irq: Option<u32>,
}

impl MsiSender for IrqSinkMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> OmniResult<()> {
        // The slot endpoint has no interrupt-controller remap table; raise
        // the fixed line, or the MSI-X vector number when none is pinned.
        let irq = self.fixed_irq.unwrap_or(desc.vector);
        self.sink.raise(irq)
    }

    fn set_irq_line(&self, gsi: u32, level: bool) -> OmniResult<()> {
        let irq = self.fixed_irq.unwrap_or(gsi);
        if level {
            self.sink.raise(irq)
        } else {
            self.sink.lower(irq)
        }
    }
}

/// The PCI host bridge: legacy config space, BAR routing and device MMIO.
pub struct PciHost {
    config_address: u32,
    host_bridge: HostBridge,
    /// x86 ICH9 LPC (00:1f.0); firmware such as OVMF reads its PMBASE.
    lpc: Option<HostBridge>,
    root_ports: Vec<RootPort>,
    /// Base of the ECAM (MMCONFIG) window; x86 defaults to [`ECAM_BASE`].
    ecam_base: u64,
    /// Optional sink for root-port INTx hotplug interrupts.
    slot_irq_handler: Option<Box<dyn FnMut(u8, bool) + Send>>,
    /// Current level driven to each root port's INTx line.
    slot_irq_levels: [bool; MAX_ROOT_PORTS],
    /// Optional interrupt sink for endpoint INTx lines.
    endpoint_irq_sink: Option<std::sync::Arc<dyn IrqSink>>,
}

impl Default for PciHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PciHost {
    pub fn new() -> Self {
        let mut host = Self::with_ecam_base(ECAM_BASE);
        host.lpc = Some(HostBridge {
            bdf: (0, 0x1f, 0),
            config: x86_lpc_config(),
        });
        host
    }

    /// Build a host bridge whose ECAM window starts at `ecam_base`.
    ///
    /// The x86 machine keeps the legacy 0xE000_0000 default; RISC-V virt uses
    /// the QEMU-compatible 0x3000_0000 window.
    pub fn with_ecam_base(ecam_base: u64) -> Self {
        let config = {
            // Q35-style host bridge / DRAM controller.
            let mut config = PciConfig::new(0x8086, 0x29c0, 0, 0x0006_0000, 0);
            config.data_mut()[0x06] |= 0x80; // fast back-to-back capable
            config
        };
        Self {
            config_address: 0,
            host_bridge: HostBridge {
                bdf: (0, 0, 0),
                config,
            },
            lpc: None,
            root_ports: Vec::new(),
            ecam_base,
            slot_irq_handler: None,
            slot_irq_levels: [false; MAX_ROOT_PORTS],
            endpoint_irq_sink: None,
        }
    }

    /// Ensure root ports up to `index` exist.
    fn ensure_root_ports(&mut self, index: usize) {
        while self.root_ports.len() <= index {
            let next = self.root_ports.len();
            self.root_ports
                .push(RootPort::new(next, ROOT_PORT_FIRST_BUS + next as u8));
        }
    }

    /// Root-port index whose bus carries `bdf`, when `bdf` is on bus 0.
    fn root_port_index_by_device(&self, device: u8) -> Option<usize> {
        (device != 0 && device != 0x1f)
            .then(|| {
                self.root_ports
                    .iter()
                    .position(|port| port.device == device)
            })
            .flatten()
    }

    /// Find the declared slot port matching an endpoint BDF.
    fn slot_port_index(&self, bdf: (u8, u8, u8)) -> Option<usize> {
        let (bus, device, function) = bdf;
        if bus == 0 || device != 0 || function > 7 {
            return None;
        }
        let index = usize::from(bus.checked_sub(ROOT_PORT_FIRST_BUS)?);
        if index >= MAX_ROOT_PORTS {
            return None;
        }
        self.root_ports
            .iter()
            .position(|port| port.slot.as_ref().is_some_and(|slot| slot.bdf == bdf))
    }

    /// Declare a root-port hotplug slot with a fixed endpoint BDF.
    ///
    /// The root port is created if necessary. The slot starts absent and
    /// powered off; `window` limits guest BAR assignment when present.
    pub fn declare_slot(
        &mut self,
        bdf: (u8, u8, u8),
        window: Option<(u64, u64)>,
        guest_requests: bool,
    ) -> OmniResult<()> {
        let (bus, device, function) = bdf;
        if bus == 0 || device != 0 || function > 7 {
            return Err(OmniError::InvalidConfig(format!(
                "invalid slot endpoint BDF {bus:02x}:{device:02x}.{function}"
            )));
        }
        let index = usize::from(bus - ROOT_PORT_FIRST_BUS);
        if index >= MAX_ROOT_PORTS {
            return Err(OmniError::InvalidConfig(format!(
                "slot bus {bus} exceeds {} root ports",
                MAX_ROOT_PORTS
            )));
        }
        if let Some(window) = window {
            if window.1 == 0 {
                return Err(OmniError::InvalidConfig(format!(
                    "slot {bus:02x}:{device:02x}.{function} MMIO window is zero"
                )));
            }
        }
        self.ensure_root_ports(index);
        self.root_ports[index].enable_slot(index, bdf, window, guest_requests)
    }

    /// Attach a function to a declared slot. Visibility is still gated by
    /// presence and power.
    pub fn bind_slot_function(
        &mut self,
        bdf: (u8, u8, u8),
        device: Box<dyn PciFunction>,
    ) -> OmniResult<()> {
        if device.bdf() != bdf {
            return Err(OmniError::InvalidConfig(format!(
                "slot function BDF {:02x}:{:02x}.{} does not match slot BDF {:02x}:{:02x}.{}",
                device.bdf().0,
                device.bdf().1,
                device.bdf().2,
                bdf.0,
                bdf.1,
                bdf.2
            )));
        }
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(OmniError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        let port = &mut self.root_ports[index];
        let target = port
            .functions
            .get_mut(usize::from(bdf.2))
            .ok_or_else(|| OmniError::InvalidConfig("invalid slot function".into()))?;
        if target.is_some() {
            return Err(OmniError::InvalidConfig(format!(
                "PCIe slot function {:02x}:{:02x}.{} is already occupied",
                bdf.0, bdf.1, bdf.2
            )));
        }
        *target = Some(device);
        Ok(())
    }

    /// Detach a function from a declared slot before presence is removed.
    pub fn detach_slot_function(&mut self, bdf: (u8, u8, u8)) -> OmniResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(OmniError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        let port = &mut self.root_ports[index];
        let Some(slot) = port.functions.get_mut(usize::from(bdf.2)) else {
            return Err(OmniError::InvalidConfig("invalid slot function".into()));
        };
        *slot = None;
        Ok(())
    }

    /// Set physical presence of a declared slot.
    pub fn set_slot_presence(&mut self, bdf: (u8, u8, u8), present: bool) -> OmniResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(OmniError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        {
            let slot = self.root_ports[index].slot.as_mut().expect("slot port");
            if slot.present != present {
                slot.present = present;
                slot.pdc = true;
                if !present {
                    // Keep the slot power controller state until the guest
                    // (pciehp) removes the device and turns power off; config
                    // and BAR visibility are already gated by `present`.
                    slot.dllsc = true;
                }
            }
        }
        self.refresh_slot_irq(index);
        Ok(())
    }

    /// Set power of a declared slot. Power requires presence.
    pub fn set_slot_power(&mut self, bdf: (u8, u8, u8), on: bool) -> OmniResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(OmniError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        {
            let slot = self.root_ports[index].slot.as_mut().expect("slot port");
            if on && !slot.present {
                return Err(OmniError::InvalidConfig(format!(
                    "slot {:02x}:{:02x}.{} is absent",
                    bdf.0, bdf.1, bdf.2
                )));
            }
            if slot.power_on != on {
                slot.power_on = on;
                slot.dllsc = true;
            }
        }
        self.refresh_slot_irq(index);
        Ok(())
    }

    /// Set attention indicator of a declared slot.
    pub fn set_slot_attention(&mut self, bdf: (u8, u8, u8), asserted: bool) -> OmniResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(OmniError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        if let Some(slot) = self.root_ports[index].slot.as_mut() {
            slot.attention = asserted;
        }
        Ok(())
    }

    /// Current state of a declared slot.
    pub fn slot_state(&self, bdf: (u8, u8, u8)) -> Option<PciSlotState> {
        let index = self.slot_port_index(bdf)?;
        self.root_ports[index]
            .slot
            .as_ref()
            .map(RootPortSlot::state)
    }

    /// Drain guest power/attention requests queued by Slot Control writes.
    pub fn take_guest_slot_requests(&mut self) -> Vec<GuestSlotRequest> {
        let mut requests = Vec::new();
        for port in &mut self.root_ports {
            if let Some(slot) = port.slot.as_mut() {
                requests.append(&mut slot.requests);
            }
        }
        requests
    }

    /// Install the sink used for root-port hotplug INTx lines.
    pub fn set_root_port_irq_handler(&mut self, handler: Box<dyn FnMut(u8, bool) + Send>) {
        self.slot_irq_handler = Some(handler);
        for index in 0..self.root_ports.len() {
            let level = self.slot_irq_level(index);
            if level != self.slot_irq_levels[index] {
                self.slot_irq_levels[index] = level;
                let gsi = ROOT_PORT_GSI_BASE.wrapping_add(index as u8);
                if let Some(handler) = self.slot_irq_handler.as_mut() {
                    handler(gsi, level);
                }
            }
        }
    }

    /// Install the interrupt sink used by slot endpoint INTx lines.
    pub fn set_endpoint_irq_sink(&mut self, sink: std::sync::Arc<dyn IrqSink>) {
        self.endpoint_irq_sink = Some(sink);
    }

    /// MsiSender adapter for slot endpoints that routes INTx to the sink
    /// installed by [`PciHost::set_endpoint_irq_sink`].
    pub fn endpoint_msi_sender(&self) -> Option<std::sync::Arc<dyn MsiSender>> {
        self.endpoint_msi_sender_for(None)
    }

    /// MsiSender adapter for a slot endpoint, optionally fixing the PLIC IRQ
    /// number instead of using the guest's Interrupt Line value (Linux writes
    /// its virtual IRQ number there, not the platform source).
    pub fn endpoint_msi_sender_for(
        &self,
        fixed_irq: Option<u32>,
    ) -> Option<std::sync::Arc<dyn MsiSender>> {
        self.endpoint_irq_sink.as_ref().map(|sink| {
            std::sync::Arc::new(IrqSinkMsiSender {
                sink: std::sync::Arc::clone(sink),
                fixed_irq,
            }) as std::sync::Arc<dyn MsiSender>
        })
    }

    fn slot_irq_level(&self, index: usize) -> bool {
        let Some(slot) = self
            .root_ports
            .get(index)
            .and_then(|port| port.slot.as_ref())
        else {
            return false;
        };
        if slot.control & SLTCTL_HPIE == 0 {
            return false;
        }
        (slot.pdc && slot.control & SLTCTL_PDCE != 0)
            || (slot.dllsc && slot.control & SLTCTL_DLLSCE != 0)
    }

    fn refresh_slot_irq(&mut self, index: usize) {
        let level = self.slot_irq_level(index);
        if self.slot_irq_levels.get(index).copied() == Some(level) {
            return;
        }
        self.slot_irq_levels[index] = level;
        let gsi = ROOT_PORT_GSI_BASE.wrapping_add(index as u8);
        if let Some(handler) = self.slot_irq_handler.as_mut() {
            handler(gsi, level);
        }
    }

    /// Intercept Slot Control/Status writes on a root-port slot.
    fn write_slot_register(
        &mut self,
        index: usize,
        register: usize,
        size: usize,
        value: u32,
    ) -> bool {
        let end = register.saturating_add(size);
        let control_range = PCIE_SLTCTL..PCIE_SLTCTL + 2;
        let status_range = PCIE_SLTSTA..PCIE_SLTSTA + 2;
        if end <= control_range.start
            || register >= status_range.end
            || (end <= status_range.start && register >= control_range.end)
        {
            return false;
        }
        let mut changed_control = false;
        let mut changed_status = false;
        {
            let Some(slot) = self.root_ports[index].slot.as_mut() else {
                return false;
            };
            // Overlay the written bytes onto the current computed words.
            let mut control = slot.control_word();
            let mut status_written = 0u16;
            for byte_index in 0..size.min(4) {
                let position = register + byte_index;
                let byte = ((value >> (8 * byte_index)) & 0xff) as u8;
                if control_range.contains(&position) {
                    let shift = (position - PCIE_SLTCTL) * 8;
                    control = (control & !(0xffu16 << shift)) | (u16::from(byte) << shift);
                    changed_control = true;
                } else if status_range.contains(&position) {
                    let shift = (position - PCIE_SLTSTA) * 8;
                    status_written |= u16::from(byte) << shift;
                    changed_status = true;
                }
            }
            if changed_control {
                let new_pcc = control & SLTCTL_PCC != 0;
                let new_attention = control & SLTCTL_AIC == SLTCTL_ATTN_IND_ON;
                slot.control = control & SLTCTL_ENABLE_MASK;
                let desired_power_on = !new_pcc;
                if slot.present {
                    if slot.guest_requests {
                        if desired_power_on != slot.power_on {
                            let action = if desired_power_on {
                                GuestSlotAction::PowerOn
                            } else {
                                GuestSlotAction::PowerOff
                            };
                            let bdf = slot.bdf;
                            slot.requests.push(GuestSlotRequest { bdf, action });
                        }
                        if new_attention != slot.attention {
                            let bdf = slot.bdf;
                            slot.requests.push(GuestSlotRequest {
                                bdf,
                                action: GuestSlotAction::Attention {
                                    asserted: new_attention,
                                },
                            });
                        }
                    }
                } else if !desired_power_on && slot.power_on {
                    // Guest cleanup after removal: accept power-off of an
                    // absent slot directly so pciehp's disable path completes.
                    slot.power_on = false;
                    slot.dllsc = true;
                }
            }
            if changed_status {
                if status_written & SLTSTA_PDC != 0 {
                    slot.pdc = false;
                }
                if status_written & SLTSTA_DLLSC != 0 {
                    slot.dllsc = false;
                }
            }
        }
        if changed_control || changed_status {
            self.refresh_slot_irq(index);
        }
        true
    }

    /// Reject BAR assignments outside a slot's declared MMIO window.
    fn enforce_slot_bar(&mut self, bdf: (u8, u8, u8)) {
        let Some(index) = self.slot_port_index(bdf) else {
            return;
        };
        let Some(window) = self.root_ports[index]
            .slot
            .as_ref()
            .and_then(|slot| slot.window)
        else {
            return;
        };
        let port = &mut self.root_ports[index];
        let Some(function) = port
            .functions
            .get_mut(usize::from(bdf.2))
            .and_then(Option::as_mut)
        else {
            return;
        };
        if let Some((base, size)) = function.bar0() {
            if base != 0 {
                let end = base.saturating_add(size);
                let window_end = window.0.saturating_add(window.1);
                if base < window.0 || end > window_end {
                    function.config_write(0x10, 4, 0);
                    function.config_write(0x14, 4, 0);
                }
            }
        }
    }

    /// BDF for the next endpoint, creating a root port if needed.
    pub fn next_bdf(&mut self) -> Option<(u8, u8, u8)> {
        if let Some(port) = self
            .root_ports
            .iter()
            .find(|port| port.functions[0].is_none() && port.slot.is_none())
        {
            return Some((port.secondary(), 0, 0));
        }
        if self.root_ports.len() >= MAX_ROOT_PORTS {
            return None;
        }
        let index = self.root_ports.len();
        let secondary = ROOT_PORT_FIRST_BUS + index as u8;
        self.root_ports.push(RootPort::new(index, secondary));
        Some((secondary, 0, 0))
    }

    /// Attach a function at the BDF's root port and function index.
    pub fn add_device(&mut self, device: Box<dyn PciFunction>) -> OmniResult<()> {
        let (bus, device_number, function) = device.bdf();
        let port = self
            .root_ports
            .iter_mut()
            .find(|port| port.secondary() == bus)
            .ok_or_else(|| OmniError::InvalidConfig(format!("no PCIe root port on bus {bus}")))?;
        if device_number != 0 || function as usize >= port.functions.len() {
            return Err(OmniError::InvalidConfig(format!(
                "invalid endpoint BDF {bus:02x}:{device_number:02x}.{function}"
            )));
        }
        if port.slot.is_some() {
            return Err(OmniError::InvalidConfig(format!(
                "PCIe bus {bus} is a declared hotplug slot; use bind_slot_function"
            )));
        }
        if port.functions[function as usize].is_some() {
            return Err(OmniError::InvalidConfig(format!(
                "PCIe function {bus:02x}:{device_number:02x}.{function} is already occupied"
            )));
        }
        port.functions[function as usize] = Some(device);
        Ok(())
    }

    fn device(&mut self, bdf: (u8, u8, u8)) -> Option<&mut dyn PciFunction> {
        let (bus, device, function) = bdf;
        if bus == 0 {
            if device == 0 && function == 0 {
                return Some(&mut self.host_bridge);
            }
            if device == 0x1f && function == 0 {
                return self.lpc.as_mut().map(|lpc| lpc as &mut dyn PciFunction);
            }
            return self
                .root_ports
                .iter_mut()
                .find(|port| device == port.device && function == 0)
                .map(|port| port as &mut dyn PciFunction);
        }
        let port = self
            .root_ports
            .iter_mut()
            .find(|port| port.secondary() == bus && device == 0)?;
        if let Some(slot) = &port.slot {
            if !slot.present || !slot.power_on {
                return None;
            }
        }
        port.functions
            .get_mut(function as usize)?
            .as_mut()
            .map(|endpoint| &mut **endpoint as &mut dyn PciFunction)
    }

    /// Find the PF that owns a VF BDF and the VF index.
    fn sriov_vf(&mut self, bdf: (u8, u8, u8)) -> Option<(&mut dyn PciFunction, usize)> {
        for port in &mut self.root_ports {
            for slot in port.functions.iter_mut() {
                let Some(device) = slot else {
                    continue;
                };
                let pf = &mut **device;
                for index in 0..MAX_VFS {
                    if pf.sriov_vf_bdf(index) == Some(bdf) {
                        return Some((pf, index));
                    }
                }
            }
        }
        None
    }

    fn decode_address(&self) -> Option<(u8, u8, u8, usize)> {
        if self.config_address & 0x8000_0000 == 0 {
            return None;
        }
        let bus = ((self.config_address >> 16) & 0xff) as u8;
        let device = ((self.config_address >> 11) & 0x1f) as u8;
        let function = ((self.config_address >> 8) & 0x07) as u8;
        let register = (self.config_address & 0xfc) as usize;
        Some((bus, device, function, register))
    }

    fn decode_ecam(&self, addr: u64, len: usize) -> Option<((u8, u8, u8), usize)> {
        let offset = addr.checked_sub(self.ecam_base)?;
        let end = offset.checked_add(len as u64)?;
        if end > ECAM_SIZE {
            return None;
        }
        let register = (offset & 0xfff) as usize;
        if register + len > 0x1000 {
            return None;
        }
        let bus = ((offset >> 20) & 0xff) as u8;
        let device = ((offset >> 15) & 0x1f) as u8;
        let function = ((offset >> 12) & 0x07) as u8;
        Some(((bus, device, function), register))
    }

    /// Handle an ECAM (MMCONFIG) read; returns false outside the window.
    pub fn ecam_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        let Some((bdf, register)) = self.decode_ecam(addr, data.len()) else {
            return false;
        };
        let debug = std::env::var_os("RHETSIM_X86_DEBUG").is_some();
        if debug {
            eprintln!(
                "pci ecam_read {:02x}:{:02x}.{} reg={register:#x} size={}",
                bdf.0,
                bdf.1,
                bdf.2,
                data.len()
            );
        }
        let mut offset = 0;
        while offset < data.len() {
            let size = (data.len() - offset).min(4);
            let direct = self
                .device(bdf)
                .map(|dev| dev.config_read(register + offset, size));
            let value = match direct {
                Some(value) => value,
                None => self.sriov_vf(bdf).map_or(0xffff_ffff, |(pf, index)| {
                    pf.sriov_vf_config_read(index, register + offset, size)
                }),
            };
            for (index, byte) in data[offset..offset + size].iter_mut().enumerate() {
                *byte = (value >> (8 * index.min(3))) as u8;
            }
            offset += size;
        }
        if debug {
            eprintln!("  -> data={data:02x?}");
        }
        true
    }

    /// Handle an ECAM (MMCONFIG) write; returns false outside the window.
    pub fn ecam_write(&mut self, addr: u64, data: &[u8]) -> bool {
        let Some((bdf, register)) = self.decode_ecam(addr, data.len()) else {
            return false;
        };
        let debug = std::env::var_os("RHETSIM_X86_DEBUG").is_some();
        if debug {
            eprintln!(
                "pci ecam_write {:02x}:{:02x}.{} reg={register:#x} data={data:02x?}",
                bdf.0, bdf.1, bdf.2
            );
        }
        let mut offset = 0;
        while offset < data.len() {
            let size = (data.len() - offset).min(4);
            let mut value = 0u32;
            for (index, byte) in data[offset..offset + size].iter().enumerate() {
                value |= (*byte as u32) << (8 * index.min(3));
            }
            let mut handled = false;
            if bdf.0 == 0 && bdf.2 == 0 {
                if let Some(port_index) = self.root_port_index_by_device(bdf.1) {
                    if self.root_ports[port_index].slot.is_some()
                        && self.write_slot_register(port_index, register + offset, size, value)
                    {
                        handled = true;
                    }
                }
            }
            if !handled {
                if let Some(dev) = self.device(bdf) {
                    dev.config_write(register + offset, size, value);
                    handled = true;
                }
            }
            if !handled {
                if let Some((pf, index)) = self.sriov_vf(bdf) {
                    pf.sriov_vf_config_write(index, register + offset, size, value);
                }
            }
            if bdf.0 != 0 {
                self.enforce_slot_bar(bdf);
            }
            offset += size;
        }
        true
    }

    /// Handle a legacy config-space I/O read.
    pub fn io_read(&mut self, port: u16, data: &mut [u8]) -> bool {
        if (0xcf8..=0xcff).contains(&port) {
            let debug = std::env::var_os("RHETSIM_X86_DEBUG").is_some();
            if debug {
                eprintln!(
                    "pci io_read port={port:#x} size={} addr={:#010x}",
                    data.len(),
                    self.config_address
                );
            }
            let mut value = 0xffff_ffff;
            if port < 0xcfc {
                value = self.config_address;
            } else if let Some((bus, device, function, register)) = self.decode_address() {
                let direct = self
                    .device((bus, device, function))
                    .map(|dev| dev.config_read(register + (port as usize - 0xcfc), data.len()));
                value = match direct {
                    Some(value) => value,
                    None => {
                        self.sriov_vf((bus, device, function))
                            .map_or(0xffff_ffff, |(pf, index)| {
                                pf.sriov_vf_config_read(
                                    index,
                                    register + (port as usize - 0xcfc),
                                    data.len(),
                                )
                            })
                    }
                };
            }
            if debug {
                eprintln!("  -> value={value:#010x}");
            }
            for (index, byte) in data.iter_mut().enumerate() {
                *byte = (value >> (8 * index.min(3))) as u8;
            }
            return true;
        }
        false
    }

    /// Handle a legacy config-space I/O write.
    pub fn io_write(&mut self, port: u16, data: &[u8]) -> bool {
        if (0xcf8..=0xcff).contains(&port) {
            let debug = std::env::var_os("RHETSIM_X86_DEBUG").is_some();
            if debug {
                eprintln!("pci io_write port={port:#x} data={data:02x?}");
            }
            let mut value = 0u32;
            for (index, byte) in data.iter().enumerate().take(4) {
                value |= (*byte as u32) << (8 * index);
            }
            if port < 0xcfc {
                let shift = (port as usize - 0xcf8) * 8;
                if data.len() == 4 {
                    self.config_address = value;
                } else {
                    let mask = !(0xffu32 << shift);
                    self.config_address = (self.config_address & mask) | (value << shift);
                }
                if debug {
                    eprintln!("  config_address -> {:#010x}", self.config_address);
                }
            } else if let Some((bus, device, function, register)) = self.decode_address() {
                if debug {
                    eprintln!(
                        "  write {bus:02x}:{device:02x}.{function} reg={register:#x} value={value:#010x}"
                    );
                }
                let bdf = (bus, device, function);
                let offset = register + (port as usize - 0xcfc);
                let mut handled = false;
                if bdf.0 == 0 && bdf.2 == 0 {
                    if let Some(port_index) = self.root_port_index_by_device(bdf.1) {
                        if self.root_ports[port_index].slot.is_some()
                            && self.write_slot_register(port_index, offset, data.len(), value)
                        {
                            handled = true;
                        }
                    }
                }
                if !handled {
                    if let Some(dev) = self.device(bdf) {
                        dev.config_write(offset, data.len(), value);
                    } else if let Some((pf, index)) = self.sriov_vf(bdf) {
                        pf.sriov_vf_config_write(index, offset, data.len(), value);
                    }
                }
                if bdf.0 != 0 {
                    self.enforce_slot_bar(bdf);
                }
            }
            return true;
        }
        false
    }

    pub fn mmio_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        if self.ecam_read(addr, data) {
            return true;
        }
        for port in &mut self.root_ports {
            if port
                .slot
                .as_ref()
                .is_some_and(|slot| !slot.present || !slot.power_on)
            {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                if let Some((base, size)) = endpoint.bar0() {
                    if base != 0 && addr >= base && addr + data.len() as u64 <= base + size {
                        return endpoint.mmio_read(addr - base, data);
                    }
                }
            }
        }
        for port in &mut self.root_ports {
            for endpoint in port.functions.iter_mut().flatten() {
                for index in 0..MAX_VFS {
                    let aperture = endpoint.sriov_vf_bar0(index);
                    if let Some((base, size)) = aperture {
                        if base != 0 && addr >= base && addr + data.len() as u64 <= base + size {
                            return endpoint.sriov_vf_mmio_read(index, addr - base, data);
                        }
                    }
                }
            }
        }
        false
    }

    pub fn mmio_write(&mut self, addr: u64, data: &[u8]) -> bool {
        if self.ecam_write(addr, data) {
            return true;
        }
        for port in &mut self.root_ports {
            if port
                .slot
                .as_ref()
                .is_some_and(|slot| !slot.present || !slot.power_on)
            {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                if let Some((base, size)) = endpoint.bar0() {
                    if base != 0 && addr >= base && addr + data.len() as u64 <= base + size {
                        return endpoint.mmio_write(addr - base, data);
                    }
                }
            }
        }
        for port in &mut self.root_ports {
            for endpoint in port.functions.iter_mut().flatten() {
                for index in 0..MAX_VFS {
                    let aperture = endpoint.sriov_vf_bar0(index);
                    if let Some((base, size)) = aperture {
                        if base != 0 && addr >= base && addr + data.len() as u64 <= base + size {
                            return endpoint.sriov_vf_mmio_write(index, addr - base, data);
                        }
                    }
                }
            }
        }
        false
    }

    /// Poll every function for host-side receive data.
    pub fn poll_rx(&mut self) {
        for port in &mut self.root_ports {
            if port
                .slot
                .as_ref()
                .is_some_and(|slot| !slot.present || !slot.power_on)
            {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                endpoint.poll_rx();
            }
        }
    }

    pub fn lock_error() -> OmniError {
        OmniError::Internal("PCI bus lock poisoned".into())
    }
}

struct HostBridge {
    bdf: (u8, u8, u8),
    config: PciConfig,
}

/// ICH9 LPC bridge at 00:1f.0 (Q35 platform).
///
/// Firmware such as OVMF reads the ACPI PM base from PMBASE (config 0x40)
/// while bringing up the platform; with no LPC device the read returns
/// 0xffffffff and the firmware computes an invalid port and spins.
fn x86_lpc_config() -> PciConfig {
    let mut config = PciConfig::new(0x8086, 0x2918, 0x02, 0x0006_0100, 0);
    config.data_mut()[0x0e] = 0x80; // multifunction device
    config.data_mut()[0x40..0x42].copy_from_slice(&0x0600u16.to_le_bytes());
    config.data_mut()[0x44] = 0x10; // ACPI_CNTL: ACPI enable
    config
}

impl PciFunction for HostBridge {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.config.read(offset, size)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        self.config.write(offset, size, value);
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        None
    }

    fn mmio_read(&mut self, _offset: u64, _data: &mut [u8]) -> bool {
        false
    }

    fn mmio_write(&mut self, _offset: u64, _data: &[u8]) -> bool {
        false
    }
}

/// A PCIe root port: a type-1 function with a PCIe capability.
struct RootPortSlot {
    bdf: (u8, u8, u8),
    present: bool,
    power_on: bool,
    attention: bool,
    window: Option<(u64, u64)>,
    guest_requests: bool,
    control: u16,
    pdc: bool,
    dllsc: bool,
    requests: Vec<GuestSlotRequest>,
}

impl RootPortSlot {
    fn new(bdf: (u8, u8, u8), window: Option<(u64, u64)>, guest_requests: bool) -> Self {
        Self {
            bdf,
            present: false,
            power_on: false,
            attention: false,
            window,
            guest_requests,
            control: 0,
            pdc: false,
            dllsc: false,
            requests: Vec::new(),
        }
    }

    fn control_word(&self) -> u16 {
        let mut control = self.control;
        if !self.power_on {
            control |= SLTCTL_PCC;
        }
        let aic = if self.attention {
            SLTCTL_ATTN_IND_ON
        } else {
            SLTCTL_AIC
        };
        control = (control & !SLTCTL_AIC) | aic;
        let pic = if self.power_on {
            SLTCTL_PWR_IND_ON
        } else {
            SLTCTL_PWR_IND_OFF
        };
        control = (control & !SLTCTL_PIC) | pic;
        control
    }

    fn status_word(&self) -> u16 {
        let mut status = 0;
        if self.present {
            status |= SLTSTA_PDS;
        }
        if self.pdc {
            status |= SLTSTA_PDC;
        }
        if self.dllsc {
            status |= SLTSTA_DLLSC;
        }
        status
    }

    fn state(&self) -> PciSlotState {
        PciSlotState {
            declared: true,
            present: self.present,
            power_on: self.power_on,
            attention: self.attention,
            window: self.window,
            guest_requests: self.guest_requests,
        }
    }
}

struct RootPort {
    device: u8,
    config: BridgeConfig,
    functions: Vec<Option<Box<dyn PciFunction>>>,
    slot: Option<RootPortSlot>,
}

impl RootPort {
    fn new(index: usize, secondary: u8) -> Self {
        Self {
            device: ROOT_PORT_DEVICES[index],
            config: BridgeConfig::new(index, secondary),
            functions: (0..8).map(|_| None).collect(),
            slot: None,
        }
    }

    fn enable_slot(
        &mut self,
        index: usize,
        bdf: (u8, u8, u8),
        window: Option<(u64, u64)>,
        guest_requests: bool,
    ) -> OmniResult<()> {
        if self.slot.is_some() {
            return Err(OmniError::InvalidConfig(format!(
                "root port {index} already has a hotplug slot"
            )));
        }
        if self.functions.iter().any(Option::is_some) {
            return Err(OmniError::InvalidConfig(format!(
                "root port {index} already has an endpoint function"
            )));
        }
        self.slot = Some(RootPortSlot::new(bdf, window, guest_requests));
        let cap = SLTCAP_HOTPLUG_CAPABLE
            | SLTCAP_HOTPLUG_SURPRISE
            | SLTCAP_POWER_CONTROLLER
            | SLTCAP_ATTN_IND
            | SLTCAP_PWR_IND
            | SLTCAP_NO_COMMAND_COMPLETED
            | ((index as u32 + 1) << 19);
        self.config.data[PCIE_SLTCAP..PCIE_SLTCAP + 4].copy_from_slice(&cap.to_le_bytes());
        self.config.data[PCIE_SLTCAP + 4..PCIE_SLTCAP + 6].copy_from_slice(&0u16.to_le_bytes());
        self.config.data[PCIE_SLTCAP + 6..PCIE_SLTCAP + 8].copy_from_slice(&0u16.to_le_bytes());
        // PCIe Capabilities register bit 8 (config 0x43 bit 0): slot
        // implemented. linux pcie_cap_has_sltctl() checks this flag before
        // binding pciehp or exposing Slot Control/Status.
        self.config.data[PCIE_CAP + 3] |= 0x01;
        // Root-port hotplug uses INTB while downstream endpoint INTA (the
        // standard swizzle from device 0) uses INTA. Linux resolves the two
        // to separate interrupt-map entries so pciehp and virtio-pci do not
        // share a threaded INTx line.
        self.config.data[0x3d] = 0x02;
        Ok(())
    }

    fn config_bytes(&self) -> [u8; 256] {
        let mut data = self.config.data;
        if let Some(slot) = &self.slot {
            data[PCIE_SLTCTL..PCIE_SLTCTL + 2].copy_from_slice(&slot.control_word().to_le_bytes());
            data[PCIE_SLTSTA..PCIE_SLTSTA + 2].copy_from_slice(&slot.status_word().to_le_bytes());
            // Link Status (config 0x52): Data Link Layer Link Active follows
            // slot presence and power so pciehp sees link down/up transitions.
            let link_status = if slot.present && slot.power_on {
                0x2012u16
            } else {
                0
            };
            data[0x52..0x54].copy_from_slice(&link_status.to_le_bytes());
        }
        data
    }

    fn secondary(&self) -> u8 {
        self.config.data[0x19]
    }
}

impl PciFunction for RootPort {
    fn bdf(&self) -> (u8, u8, u8) {
        (0, self.device, 0)
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        if self.slot.is_none() {
            return self.config.read(offset, size);
        }
        let data = self.config_bytes();
        let mut value = 0u32;
        for index in 0..size.min(4) {
            value |= u32::from(data.get(offset + index).copied().unwrap_or(0)) << (8 * index);
        }
        value
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        // Slot Control/Status writes are intercepted by PciHost; keep the
        // static config path for callers invoking the function directly.
        self.config.write(offset, size, value);
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        None
    }

    fn mmio_read(&mut self, _offset: u64, _data: &mut [u8]) -> bool {
        false
    }

    fn mmio_write(&mut self, _offset: u64, _data: &[u8]) -> bool {
        false
    }
}

struct BridgeConfig {
    data: [u8; 256],
}

impl BridgeConfig {
    fn new(index: usize, secondary: u8) -> Self {
        let mut data = [0u8; 256];
        data[0x00..0x02].copy_from_slice(&0x8086u16.to_le_bytes());
        data[0x02..0x04].copy_from_slice(&(0x2940u16 + 2 * index as u16).to_le_bytes());
        data[0x08] = 0x02; // revision
        data[0x09..0x0c].copy_from_slice(&[0x00, 0x04, 0x06]); // PCI-to-PCI bridge
        data[0x0e] = 0x01; // header type 1
        data[0x06] = 0x10; // status: capabilities list
        data[0x18] = 0; // primary bus
        data[0x19] = secondary;
        data[0x1a] = secondary; // subordinate bus
        data[0x34] = 0x40; // capability pointer
        data[0x3c] = ROOT_PORT_GSI_BASE.wrapping_add(index as u8);
        data[0x3d] = 0x01; // INTA#

        // PCIe capability: version 2, root port.
        data[0x40] = 0x10;
        data[0x41] = 0x00;
        data[0x42] = 0x42; // version 2 | root port << 4
        data[0x44..0x48].copy_from_slice(&0u32.to_le_bytes()); // device caps
        let link_caps = 0x12u32 | ((index as u32 + 1) << 24); // 5 GT/s, x1
        data[0x4c..0x50].copy_from_slice(&link_caps.to_le_bytes());
        // Link status: speed 2 (5 GT/s), width 1, DLL link active.
        data[0x52..0x54].copy_from_slice(&0x2012u16.to_le_bytes());
        Self { data }
    }

    fn read(&self, offset: usize, size: usize) -> u32 {
        let mut value = 0u32;
        for index in 0..size.min(4) {
            value |= u32::from(self.data.get(offset + index).copied().unwrap_or(0)) << (8 * index);
        }
        value
    }

    fn write(&mut self, offset: usize, size: usize, value: u32) {
        for index in 0..size.min(4) {
            let byte_offset = offset + index;
            if Self::is_writable(byte_offset) {
                self.data[byte_offset] = ((value >> (8 * index)) & 0xff) as u8;
            }
        }
    }

    fn is_writable(offset: usize) -> bool {
        // Root Status (PCIe capability + 0x20, config 0x60) is read-only in
        // this model. Its PME status bit is write-1-to-clear in hardware, but
        // there is no PME source, so a write must not set it: Linux clears it
        // by writing 1, and storing that write would leave a permanent
        // pending PME that the shared INTx handler reports as spurious.
        matches!(
            offset,
            0x04..=0x05
                | 0x19
                | 0x1a
                | 0x1c..=0x1f
                | 0x20..=0x2b
                | 0x3c
                | 0x3e..=0x3f
                | 0x48..=0x49
                | 0x50..=0x51
                | 0x58..=0x59
                | 0x5c..=0x5d
        )
    }
}

/// ECAM (MMCONFIG) memory window backed by a shared [`PciHost`].
pub struct PciEcamTarget {
    /// Shared host bridge.
    pub pci: std::sync::Arc<std::sync::Mutex<PciHost>>,
    /// Window base address.
    pub base: u64,
    /// Window size.
    pub size: u64,
}

fn mem_access_len(size: rhetsim_core::mem::MemAccessSize) -> OmniResult<usize> {
    use rhetsim_core::mem::MemAccessSize;
    match size {
        MemAccessSize::U8 => Ok(1),
        MemAccessSize::U16 => Ok(2),
        MemAccessSize::U32 => Ok(4),
        MemAccessSize::U64 => Ok(8),
        MemAccessSize::U128 => Err(OmniError::InvalidAccessSize(16)),
    }
}

impl rhetsim_core::mem::MemTarget for PciEcamTarget {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, offset: u64, size: rhetsim_core::mem::MemAccessSize) -> OmniResult<u64> {
        let len = mem_access_len(size)?;
        let mut data = [0u8; 8];
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.ecam_read(addr, &mut data[..len]) {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(u64::from_le_bytes(data))
    }
    fn write(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        value: u64,
    ) -> OmniResult<()> {
        let len = mem_access_len(size)?;
        let bytes = value.to_le_bytes();
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.ecam_write(addr, &bytes[..len]) {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(())
    }
}

/// PCI MMIO window that routes BAR accesses to attached functions.
pub struct PciMmioTarget {
    /// Shared host bridge.
    pub pci: std::sync::Arc<std::sync::Mutex<PciHost>>,
    /// Window base address.
    pub base: u64,
    /// Window size.
    pub size: u64,
}

impl rhetsim_core::mem::MemTarget for PciMmioTarget {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, offset: u64, size: rhetsim_core::mem::MemAccessSize) -> OmniResult<u64> {
        let len = mem_access_len(size)?;
        let mut data = [0u8; 8];
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.mmio_read(addr, &mut data[..len]) {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(u64::from_le_bytes(data))
    }
    fn write(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        value: u64,
    ) -> OmniResult<()> {
        let len = mem_access_len(size)?;
        let bytes = value.to_le_bytes();
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.mmio_write(addr, &bytes[..len]) {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct SinkLog {
        raises: std::sync::Mutex<Vec<u32>>,
    }

    impl IrqSink for SinkLog {
        fn raise(&self, irq_num: u32) -> OmniResult<()> {
            self.raises.lock().unwrap().push(irq_num);
            Ok(())
        }
        fn lower(&self, _irq_num: u32) -> OmniResult<()> {
            Ok(())
        }
        fn irq_count(&self) -> u32 {
            64
        }
    }

    #[test]
    fn irq_sink_msi_sender_delivers_msix_vectors() {
        let sink = std::sync::Arc::new(SinkLog::default());
        let sender = IrqSinkMsiSender {
            sink: sink.clone() as std::sync::Arc<dyn IrqSink>,
            fixed_irq: None,
        };
        sender
            .send_msi(&MsiDesc {
                addr: 0xFEE0_0000,
                data: 0x40,
                vector: 3,
            })
            .expect("send");
        assert_eq!(&*sink.raises.lock().unwrap(), &[3]);
        // A pinned line wins over the vector number.
        let pinned = IrqSinkMsiSender {
            sink: sink.clone() as std::sync::Arc<dyn IrqSink>,
            fixed_irq: Some(42),
        };
        pinned
            .send_msi(&MsiDesc {
                addr: 0xFEE0_0000,
                data: 0x40,
                vector: 3,
            })
            .expect("send");
        assert_eq!(&*sink.raises.lock().unwrap(), &[3, 42]);
    }

    #[test]
    fn bar_sizing_and_assignment() {
        let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
        assert_eq!(config.read(0x10, 4), 0);
        config.write(0x10, 4, 0xffff_ffff);
        assert_eq!(config.read(0x10, 4), 0xffff_c000);
        config.write(0x10, 4, 0x8000_1234);
        assert_eq!(config.bar0_base(), 0x8000_0000);
    }

    #[test]
    fn function_level_reset_latches_and_self_clears() {
        let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
        let data = config.data_mut();
        data[0x34] = 0x50;
        data[0x50] = 0x10;
        data[0x52] = 0x02;
        config.enable_flr(0x50).expect("enable FLR");
        assert_ne!(config.read(0x54, 4) & (1 << 28), 0, "FLR capability");

        config.write(0x04, 2, 0x2); // memory enable
        config.write(0x58, 2, 0x8000); // Device Control FLR bit
        assert!(config.flr_pending());
        assert_eq!(config.read(0x58, 2) & 0x8000, 0, "FLR bit self-clears");
        assert_eq!(config.read(0x04, 2) & 0x2, 0, "command register resets");

        assert!(config.take_flr());
        assert!(!config.flr_pending());
        config.write(0x58, 2, 0x0000);
        assert!(!config.flr_pending(), "plain writes do not latch");
    }

    #[test]
    fn config_round_trip() {
        let config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
        assert_eq!(config.read(0x00, 2), 0x1af4);
        assert_eq!(config.read(0x02, 2), 0x1042);
        assert_eq!(config.read(0x0b, 1), 0x01); // mass storage base class
        assert_eq!(config.read(0x09, 1), 0x00);
    }

    #[test]
    fn bar64_sizing_and_assignment() {
        let mut config = PciConfig::new_64(0x1af4, 0x1042, 1, 0x010000, 0x4000);
        config.write(0x10, 4, 0xffff_ffff);
        assert_eq!(config.read(0x10, 4), 0xffff_c00c);
        config.write(0x14, 4, 0xffff_ffff);
        assert_eq!(config.read(0x14, 4), 0);
        config.write(0x10, 4, 0x8000_0000);
        config.write(0x14, 4, 0x0000_0001);
        assert_eq!(config.bar0_base(), 0x1_8000_0000);
        assert_eq!(config.read(0x10, 4) & 0xf, 0xc);
    }

    #[test]
    fn ecam_config_access() {
        let mut host = PciHost::new();
        let mut id = [0u8; 4];
        assert!(host.ecam_read(ECAM_BASE, &mut id));
        assert_eq!(u32::from_le_bytes(id) & 0xffff, 0x8086);
        assert!(host.ecam_write(ECAM_BASE + 4, &[0x02, 0x00]));
        let mut command = [0u8; 2];
        assert!(host.ecam_read(ECAM_BASE + 4, &mut command));
        assert_eq!(command, [0x02, 0x00]);
        let mut outside = [0u8; 4];
        assert!(!host.ecam_read(ECAM_BASE + ECAM_SIZE, &mut outside));
    }

    struct TestEndpoint {
        bdf: (u8, u8, u8),
        config: PciConfig,
        value: u32,
    }

    impl TestEndpoint {
        fn new(bdf: (u8, u8, u8)) -> Self {
            Self {
                bdf,
                config: PciConfig::new(0x1234, 0x5678, 0, 0x020000, 0x1000),
                value: 0,
            }
        }
    }

    impl PciFunction for TestEndpoint {
        fn bdf(&self) -> (u8, u8, u8) {
            self.bdf
        }

        fn config_read(&mut self, offset: usize, size: usize) -> u32 {
            self.config.read(offset, size)
        }

        fn config_write(&mut self, offset: usize, size: usize, value: u32) {
            self.config.write(offset, size, value);
        }

        fn bar0(&self) -> Option<(u64, u64)> {
            let base = self.config.bar0_base();
            (base != 0).then_some((base, 0x1000))
        }

        fn mmio_read(&mut self, _offset: u64, data: &mut [u8]) -> bool {
            for (index, byte) in data.iter_mut().enumerate() {
                *byte = (self.value >> (8 * index.min(3))) as u8;
            }
            true
        }

        fn mmio_write(&mut self, _offset: u64, data: &[u8]) -> bool {
            let mut value = 0u32;
            for (index, byte) in data.iter().enumerate().take(4) {
                value |= (*byte as u32) << (8 * index);
            }
            self.value = value;
            true
        }

        fn sriov_vf_bdf(&self, index: usize) -> Option<(u8, u8, u8)> {
            self.config.sriov_vf_bdf(index)
        }

        fn sriov_vf_config_read(&mut self, index: usize, offset: usize, size: usize) -> u32 {
            self.config.sriov_vf_config_read(index, offset, size)
        }

        fn sriov_vf_config_write(&mut self, index: usize, offset: usize, size: usize, value: u32) {
            let _ = self
                .config
                .sriov_vf_config_write(index, offset, size, value);
        }
    }

    #[test]
    fn root_port_config_and_endpoint_routing() {
        let mut host = PciHost::new();
        let bdf = host.next_bdf().expect("first root port");
        assert_eq!(bdf, (1, 0, 0));
        host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();

        // Root port at 00:1c.0.
        let root_port = ECAM_BASE + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
        let mut data = [0u8; 4];
        assert!(host.ecam_read(root_port, &mut data));
        assert_eq!(u32::from_le_bytes(data) & 0xffff, 0x8086);
        let mut header = [0u8; 2];
        assert!(host.ecam_read(root_port + 0x0e, &mut header));
        assert_eq!(header[0], 0x01);
        assert!(host.ecam_read(root_port + 0x18, &mut header));
        assert_eq!(header[0], 0x00); // primary bus
        assert_eq!(header[1], 0x01); // secondary bus
        let mut cap = [0u8; 8];
        assert!(host.ecam_read(root_port + 0x40, &mut cap));
        assert_eq!(cap[0], 0x10); // PCIe capability
        assert_eq!(cap[2], 0x42); // version 2, root port
        let mut link = [0u8; 2];
        assert!(host.ecam_read(root_port + 0x52, &mut link));
        assert_eq!(u16::from_le_bytes(link), 0x2012);

        // Endpoint behind the port at 01:00.0.
        let endpoint = ECAM_BASE + (1 << 20);
        let mut id = [0u8; 4];
        assert!(host.ecam_read(endpoint, &mut id));
        assert_eq!(u32::from_le_bytes(id), 0x5678_1234);

        // Bus numbers are writable; routing follows the bridge.
        assert!(host.ecam_write(root_port + 0x19, &[0x03]));
        let endpoint_bus3 = ECAM_BASE + (3 << 20);
        assert!(host.ecam_read(endpoint_bus3, &mut id));
        assert_eq!(u32::from_le_bytes(id), 0x5678_1234);
        assert!(host.ecam_write(root_port + 0x19, &[0x01]));

        assert_eq!(host.next_bdf(), Some((2, 0, 0)));
    }

    #[test]
    fn multifunction_config_and_mmio_routing() {
        let mut host = PciHost::new();
        let bdf = host.next_bdf().expect("first root port");
        let mut function0 = TestEndpoint::new(bdf);
        function0.config.set_multifunction();
        host.add_device(Box::new(function0)).unwrap();
        let function1_bdf = (bdf.0, 0, 1);
        let mut function1 = TestEndpoint::new(function1_bdf);
        function1.config.set_multifunction();
        host.add_device(Box::new(function1)).unwrap();

        // The second function is visible through ECAM and has its own config.
        let endpoint = ECAM_BASE + (u64::from(bdf.0) << 20) + (1 << 12);
        let mut id = [0u8; 4];
        assert!(host.ecam_read(endpoint, &mut id));
        assert_eq!(u32::from_le_bytes(id), 0x5678_1234);
        let mut header = [0u8; 1];
        assert!(host.ecam_read(endpoint + 0x0e, &mut header));
        assert_eq!(header[0], 0x80);

        // Program distinct BARs and verify MMIO reaches the right function.
        let endpoint0 = ECAM_BASE + (u64::from(bdf.0) << 20);
        assert!(host.ecam_write(endpoint0 + 0x10, &0x8000_0000u32.to_le_bytes()));
        assert!(host.ecam_write(endpoint + 0x10, &0x8000_1000u32.to_le_bytes()));
        let mut value = [0u8; 4];
        assert!(host.mmio_read(0x8000_0000, &mut value));
        assert_eq!(u32::from_le_bytes(value), 0);
        assert!(host.mmio_write(0x8000_1000, &0x1122_3344u32.to_le_bytes()));
        assert!(host.mmio_read(0x8000_1000, &mut value));
        assert_eq!(u32::from_le_bytes(value), 0x1122_3344);
        assert!(host.mmio_read(0x8000_0000, &mut value));
        assert_eq!(u32::from_le_bytes(value), 0);

        // A second function at an occupied slot is rejected.
        assert!(host
            .add_device(Box::new(TestEndpoint::new(function1_bdf)))
            .is_err());
    }

    #[test]
    fn sriov_capability_and_vf_config_round_trip() {
        let mut config = PciConfig::new(0x1b36, 0x5256, 1, 0x000b_4000, 0x1000);
        config
            .enable_sriov((1, 0, 0), 2, 0x5257, 0x1000)
            .expect("enable SR-IOV");

        // Extended capability header: ID 0x0010, version 1.
        let header = config.read(0x100, 4);
        assert_eq!(header & 0xffff, 0x0010);
        assert_eq!((header >> 16) & 0xf, 1);
        assert_eq!(config.read(0x10c, 2), 2); // InitialVFs
        assert_eq!(config.read(0x10e, 2), 2); // TotalVFs
        assert_eq!(config.sriov_vf_device_id(), Some(0x5257));
        assert_eq!(config.sriov_enabled_vfs(), 0);

        config.write(0x110, 2, 2); // NumVFs
        config.write(0x108, 2, 1); // VF Enable
        assert_eq!(config.sriov_num_vfs(), 2);
        assert_eq!(config.sriov_enabled_vfs(), 2);
        // PF RID 0x100 + VF offset 1 + index * stride 1.
        assert_eq!(config.sriov_vf_bdf(0), Some((1, 0, 1)));
        assert_eq!(config.sriov_vf_bdf(1), Some((1, 0, 2)));
        assert_eq!(config.sriov_vf_bdf(2), None);

        // VF config: VF device ID, command register and BAR0 aperture.
        assert_eq!(config.sriov_vf_config_read(0, 0x02, 2), 0x5257);
        let _ = config.sriov_vf_config_write(0, 0x04, 2, 0x0002);
        assert_eq!(config.sriov_vf_config_read(0, 0x04, 2), 2);

        config.write(0x124, 4, 0xffff_ffff); // size the VF BAR
        assert_eq!(config.read(0x124, 4), 0xffff_f000);
        config.write(0x124, 4, 0x8000_2000);
        assert_eq!(config.sriov_vf_config_read(0, 0x10, 4), 0x8000_2000);
        assert_eq!(config.sriov_vf_config_read(1, 0x10, 4), 0x8000_3000);

        // FLR (Device Control bit 15) clears the VF command register.
        assert!(config.sriov_vf_config_write(0, 0x58, 2, 0x8000));
        assert_eq!(config.sriov_vf_config_read(0, 0x04, 2), 0);

        // Disabling VFs hides every VF config space.
        config.write(0x108, 2, 0);
        assert_eq!(config.sriov_enabled_vfs(), 0);
        assert_eq!(config.sriov_vf_config_read(0, 0x00, 4), 0xffff_ffff);
        assert_eq!(config.sriov_vf_bdf(0), None);
    }

    #[test]
    fn pci_host_routes_vf_config_space() {
        let mut host = PciHost::new();
        let bdf = host.next_bdf().expect("first root port");
        let mut endpoint = TestEndpoint::new(bdf);
        endpoint
            .config
            .enable_sriov(bdf, 1, 0x5679, 0x1000)
            .expect("enable SR-IOV");
        host.add_device(Box::new(endpoint)).unwrap();

        let pf = ECAM_BASE + (u64::from(bdf.0) << 20);
        assert!(host.ecam_write(pf + 0x110, &1u16.to_le_bytes())); // NumVFs
        assert!(host.ecam_write(pf + 0x108, &1u16.to_le_bytes())); // VF Enable

        // VF0 is PF RID + 1: bus 1, device 0, function 1.
        let vf = pf + (1 << 12);
        let mut id = [0u8; 4];
        assert!(host.ecam_read(vf, &mut id));
        assert_eq!(u32::from_le_bytes(id), 0x5679_1234);

        assert!(host.ecam_write(vf + 0x04, &2u16.to_le_bytes()));
        let mut command = [0u8; 2];
        assert!(host.ecam_read(vf + 0x04, &mut command));
        assert_eq!(u16::from_le_bytes(command), 2);

        assert!(host.ecam_write(vf + 0x58, &0x8000u16.to_le_bytes())); // FLR
        assert!(host.ecam_read(vf + 0x04, &mut command));
        assert_eq!(u16::from_le_bytes(command), 0);

        // Turning VF Enable off removes the function from the bus.
        assert!(host.ecam_write(pf + 0x108, &0u16.to_le_bytes()));
        assert!(host.ecam_read(vf, &mut id));
        assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);
    }

    #[test]
    fn bridge_windows_are_writable() {
        let mut host = PciHost::new();
        let bdf = host.next_bdf().unwrap();
        host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();
        let root_port = ECAM_BASE + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
        assert!(host.ecam_write(root_port + 0x20, &[0x01, 0x00]));
        assert!(host.ecam_write(root_port + 0x22, &[0x02, 0x00]));
        let mut base = [0u8; 2];
        assert!(host.ecam_read(root_port + 0x20, &mut base));
        assert_eq!(base, [0x01, 0x00]);
        let mut limit = [0u8; 2];
        assert!(host.ecam_read(root_port + 0x22, &mut limit));
        assert_eq!(limit, [0x02, 0x00]);
    }
    #[test]
    fn declared_slot_exposes_native_hotplug_registers_and_gates_visibility() {
        let mut host = PciHost::with_ecam_base(0x3000_0000);
        let bdf = (1, 0, 0);
        host.declare_slot(bdf, Some((0x4000_0000, 0x4000)), true)
            .unwrap();
        host.bind_slot_function(bdf, Box::new(TestEndpoint::new(bdf)))
            .unwrap();
        let root_port = 0x3000_0000 + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
        let endpoint = 0x3000_0000 + (1 << 20);

        // Slot implemented + slot capability bits.
        let mut data = [0u8; 4];
        assert!(host.ecam_read(root_port + 0x40, &mut data));
        assert_ne!(u32::from_le_bytes(data) & (1 << 24), 0, "slot implemented");
        assert!(host.ecam_read(root_port + 0x54, &mut data));
        let sltcap = u32::from_le_bytes(data);
        assert_ne!(sltcap & 0x40, 0, "hotplug capable");
        assert_ne!(sltcap & 0x8, 0, "attention indicator");
        assert_ne!(sltcap & 0x10, 0, "power indicator");
        assert_ne!(sltcap & 0x40000, 0, "no command completed");

        // Absent/powered off: endpoint config reads all ones.
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
        let slot = host.slot_state(bdf).unwrap();
        assert!(!slot.present && !slot.power_on);

        // Presence changes status and asserts INTx once the guest enables it.
        let irq = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let irq_sink = std::sync::Arc::clone(&irq);
        host.set_root_port_irq_handler(Box::new(move |gsi, level| {
            irq_sink.lock().unwrap().push((gsi, level));
        }));
        let mut sltctl = [0u8; 2];
        assert!(host.ecam_read(root_port + 0x58, &mut sltctl));
        let enable = (u16::from_le_bytes(sltctl) | 0x0028 | 0x1000).to_le_bytes();
        assert!(host.ecam_write(root_port + 0x58, &enable));
        host.set_slot_presence(bdf, true).unwrap();
        assert_eq!(
            irq.lock().unwrap().last().copied(),
            Some((ROOT_PORT_GSI_BASE, true)),
            "hotplug interrupt asserted"
        );
        assert!(host.ecam_read(root_port + 0x5a, &mut sltctl));
        let status = u16::from_le_bytes(sltctl);
        assert_ne!(status & 0x40, 0, "presence detect state");
        assert_ne!(status & 0x08, 0, "presence detect changed");

        // Still gated while powered off.
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
        host.set_slot_power(bdf, true).unwrap();
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0x5678_1234);

        // BAR must fall inside the declared window.
        assert!(host.ecam_write(endpoint + 0x10, &0x8000_0000u32.to_le_bytes()));
        assert!(host.ecam_read(endpoint + 0x10, &mut data));
        assert_eq!(u32::from_le_bytes(data) & !0xf, 0);
        assert!(host.ecam_write(endpoint + 0x10, &0x4000_1000u32.to_le_bytes()));
        assert!(host.ecam_read(endpoint + 0x10, &mut data));
        assert_eq!(u32::from_le_bytes(data) & !0xf, 0x4000_1000);

        // Guest W1C clears change bits.
        let clear = 0x0108u16.to_le_bytes();
        assert!(host.ecam_write(root_port + 0x5a, &clear));
        assert_eq!(
            irq.lock().unwrap().last().copied(),
            Some((ROOT_PORT_GSI_BASE, false)),
            "hotplug interrupt deasserted after W1C"
        );
        assert!(host.ecam_read(root_port + 0x5a, &mut sltctl));
        assert_eq!(u16::from_le_bytes(sltctl) & 0x08, 0);

        // Power off hides config and MMIO again; detach + presence removes it.
        host.set_slot_power(bdf, false).unwrap();
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
        host.detach_slot_function(bdf).unwrap();
        host.set_slot_presence(bdf, false).unwrap();
        assert!(!host.slot_state(bdf).unwrap().present);
    }

    #[test]
    fn guest_slot_control_writes_are_mediated_requests() {
        let mut host = PciHost::with_ecam_base(0x3000_0000);
        let bdf = (1, 0, 0);
        host.declare_slot(bdf, None, true).unwrap();
        host.set_slot_presence(bdf, true).unwrap();
        let root_port = 0x3000_0000 + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
        // Guest requests power on (PCC=0) after previously being off.
        let control = 0x0028u16.to_le_bytes();
        assert!(host.ecam_write(root_port + 0x58, &control));
        let requests = host.take_guest_slot_requests();
        assert!(requests
            .iter()
            .any(|request| request.bdf == bdf && request.action == GuestSlotAction::PowerOn));
        assert!(!host.slot_state(bdf).unwrap().power_on);
        // Platform applies it; then a guest power-off request is queued.
        host.set_slot_power(bdf, true).unwrap();
        let control = (0x0028u16 | 0x0400).to_le_bytes();
        assert!(host.ecam_write(root_port + 0x58, &control));
        let requests = host.take_guest_slot_requests();
        assert!(requests
            .iter()
            .any(|request| request.action == GuestSlotAction::PowerOff));
        // Guest requests disabled: write is ignored, no request queued.
        let mut guest_off = PciHost::with_ecam_base(0x3000_0000);
        guest_off.declare_slot(bdf, None, false).unwrap();
        guest_off.set_slot_presence(bdf, true).unwrap();
        assert!(guest_off.ecam_write(root_port + 0x58, &0u16.to_le_bytes()));
        assert!(guest_off.take_guest_slot_requests().is_empty());
    }
}
