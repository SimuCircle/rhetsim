//! PCI configuration space and SR-IOV capability state.

use rhetsim_core::error::{RhetError, RhetResult};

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

/// Walk the standard PCI capability list for `cap_id`.
fn find_capability(data: &[u8], cap_id: u8) -> Option<usize> {
    if data.len() < 0x35 {
        return None;
    }
    let mut pointer = usize::from(data[0x34] & !0x3);
    let mut steps = 0;
    while pointer >= 0x40 && pointer + 2 <= data.len() && steps < 48 {
        if data[pointer] & 0x7f == cap_id {
            return Some(pointer);
        }
        let next = usize::from(data[pointer + 1] & !0x3);
        if next == 0 || next <= pointer {
            break;
        }
        pointer = next;
        steps += 1;
    }
    None
}

/// Writable bit mask for one legacy config-space byte.
///
/// Standard writable fields are limited to Command and Interrupt Line.
/// Capability IDs/next pointers/table offsets and PCIe Device Capabilities
/// (including the FLR-capable bit) are read-only; MSI-X Message Control only
/// exposes the enable/function-mask bits at byte 3 of the capability, and
/// PCIe Device/Link Control remain writable.
fn config_byte_write_mask(data: &[u8], position: usize) -> u8 {
    if matches!(position, 0x04..=0x05 | 0x3c) {
        return 0xff;
    }
    if let Some(cap) = find_capability(data, 0x11) {
        if position == cap + 3 {
            return 0xc0;
        }
    }
    if let Some(cap) = find_capability(data, 0x10) {
        if (cap + 8..cap + 10).contains(&position) || (cap + 0x10..cap + 0x12).contains(&position) {
            return 0xff;
        }
    }
    0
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
            let mask = config_byte_write_mask(&self.vf_config[index], position);
            if mask != 0 {
                let byte_value = ((value >> (8 * byte)) & 0xff) as u8;
                self.vf_config[index][position] =
                    (self.vf_config[index][position] & !mask) | (byte_value & mask);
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
    bar0_committed: u64,
    bar0_low_staged: Option<u32>,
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
            bar0_committed: 0,
            bar0_low_staged: None,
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
        self.bar0_committed = 0;
        self.bar0_low_staged = None;
    }

    /// Mark a type-0 function as part of a multifunction device.
    pub fn set_multifunction(&mut self) {
        self.data[0x0e] |= 0x80;
    }

    pub fn bar0_base(&self) -> u64 {
        if self.bar0_size == 0 || self.bar0_probing {
            return 0;
        }
        self.bar0_committed
    }

    /// Whether BAR0 is a 64-bit memory BAR (BAR0 + BAR1).
    pub fn bar0_is_64(&self) -> bool {
        self.bar0_64
    }

    pub fn msix_control(&self) -> u16 {
        u16::from_le_bytes([self.data[0x42], self.data[0x43]])
    }

    /// Whether the MSI-X enable bit (Message Control bit 15) is set.
    pub fn msix_function_enabled(&self) -> bool {
        self.msix_control() & 0x8000 != 0
    }

    /// Whether the MSI-X function mask bit (Message Control bit 14) is set.
    pub fn msix_function_masked(&self) -> bool {
        self.msix_control() & 0x4000 != 0
    }

    /// Whether MSI-X is enabled and not function-masked.
    pub fn msix_enabled(&self) -> bool {
        self.msix_function_enabled() && !self.msix_function_masked()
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
                self.bar0_low_staged = None;
                self.bar0_committed = 0;
            } else {
                self.bar0_probing = false;
                let size_mask = self.bar0_size.saturating_sub(1);
                let base = value & !size_mask & !0xf;
                let type_bits = if self.bar0_64 { 0xCu32 } else { 0 };
                self.data[0x10..0x14].copy_from_slice(&(base | type_bits).to_le_bytes());
                if self.bar0_64 {
                    // Defer the effective BAR update until the high dword is
                    // written so a dword-wise 64-bit BAR update is atomic.
                    self.bar0_low_staged = Some(base);
                } else {
                    self.bar0_committed = u64::from(base);
                }
            }
            return;
        }
        if offset == 0x14 && size == 4 && self.bar0_64 {
            if value == 0xffff_ffff {
                self.bar1_probing = true;
            } else {
                self.bar1_probing = false;
                self.data[0x14..0x18].copy_from_slice(&value.to_le_bytes());
                let size_mask = self.bar0_size.saturating_sub(1);
                let low = self
                    .bar0_low_staged
                    .take()
                    .unwrap_or_else(|| self.read_u32(0x10) & !size_mask & !0xf);
                self.bar0_committed = (u64::from(value) << 32) | u64::from(low);
            }
            return;
        }
        // BAR1-5 and the read-only identification fields are ignored.
        if (0x18..0x28).contains(&offset) {
            return;
        }
        for index in 0..size.min(4) {
            let byte_offset = offset + index;
            let mask = config_byte_write_mask(&self.data, byte_offset);
            if mask != 0 {
                let byte = ((value >> (8 * index)) & 0xff) as u8;
                self.data[byte_offset] = (self.data[byte_offset] & !mask) | (byte & mask);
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

    /// Advertise and latch function-level reset (FLR).
    ///
    /// `cap_offset` is the standard PCIe capability; Device Control lives at
    /// `cap_offset + 0x08`. The FLR capability bit (Device Capabilities bit
    /// 28) is set here and a guest write of Device Control bit 15 sets the
    /// [`PciConfig::take_flr`] latch after self-clearing.
    pub fn enable_flr(&mut self, cap_offset: usize) -> RhetResult<()> {
        if cap_offset + 0x10 > CONFIG_SPACE_SIZE || self.data[cap_offset] != 0x10 {
            return Err(RhetError::InvalidConfig(format!(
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
    ) -> RhetResult<()> {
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
    ) -> RhetResult<()> {
        let initial_vfs = initial_vfs.min(MAX_VFS as u16);
        if initial_vfs == 0 {
            return Err(RhetError::InvalidConfig(
                "SR-IOV requires at least one VF".to_string(),
            ));
        }
        if vf_bar0_size < 0x1000 || !vf_bar0_size.is_power_of_two() {
            return Err(RhetError::InvalidConfig(format!(
                "invalid VF BAR0 size {vf_bar0_size:#x} (power of two, >= 0x1000)"
            )));
        }
        if vf_offset == 0 || vf_stride == 0 {
            return Err(RhetError::InvalidConfig(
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

    /// Clear the PF-assigned VF BAR0 aperture (out-of-window rejection).
    pub fn clear_sriov_vf_bar0(&mut self) {
        if let Some(sriov) = &mut self.sriov {
            sriov.vf_bar0_probing = false;
            self.data[SRIOV_VF_BAR0..SRIOV_VF_BAR0 + 4].fill(0);
        }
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
