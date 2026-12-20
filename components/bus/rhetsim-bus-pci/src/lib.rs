//! PCIe bus — ECAM config space, BDF routing, BAR mapping, root complex
//!
//! Type 0 config header layout (256 bytes):
//!   0x00  vendor_id (u16) + device_id (u16)
//!   0x04  command (u16) + status (u16)
//!   0x08  revision_id (u8) + class_code (u24)
//!   0x0C  cache_line_size (u8) + latency_timer (u8) + header_type (u8) + bist (u8)
//!   0x10–0x24  BAR0–BAR5 (6 × u32)
//!
//! ECAM address decoding:
//!   addr = ecam_base + (bus << 20 | device << 15 | function << 12 | offset)

use rhetsim_kit::sync::RwLockExt;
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

use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_kit::unit::{Unit, UnitCaps, UnitId};
use std::sync::{Arc, RwLock};

const CONFIG_SPACE_SIZE: usize = 256;
const BAR_COUNT: usize = 6;

pub const CFG_VENDOR_ID: usize = 0x00;
pub const CFG_DEVICE_ID: usize = 0x02;
// Standard Type 0 config fields; some offsets are reserved for future
// capability/interrupt support and are intentionally kept here.
#[allow(dead_code)]
pub const CFG_COMMAND: usize = 0x04;
const CFG_STATUS: usize = 0x06;
const CFG_REVISION: usize = 0x08;
const CFG_CLASS_CODE: usize = 0x09;
pub const CFG_HEADER_TYPE: usize = 0x0E;
pub const CFG_BAR0: usize = 0x10;
#[allow(dead_code)]
const CFG_SUBSYS_VENDOR: usize = 0x2C;
#[allow(dead_code)]
const CFG_SUBSYS_ID: usize = 0x2E;
#[allow(dead_code)]
const CFG_INT_LINE: usize = 0x3C;
#[allow(dead_code)]
const CFG_INT_PIN: usize = 0x3D;

pub struct PcieConfigSpace {
    data: [u8; CONFIG_SPACE_SIZE],
}

impl PcieConfigSpace {
    pub fn new(vendor_id: u16, device_id: u16, class_code: u32) -> Self {
        let mut data = [0u8; CONFIG_SPACE_SIZE];
        data[CFG_VENDOR_ID..CFG_VENDOR_ID + 2].copy_from_slice(&vendor_id.to_le_bytes());
        data[CFG_DEVICE_ID..CFG_DEVICE_ID + 2].copy_from_slice(&device_id.to_le_bytes());
        let cc_bytes = class_code.to_le_bytes();
        data[CFG_CLASS_CODE] = cc_bytes[0];
        data[CFG_CLASS_CODE + 1] = cc_bytes[1];
        data[CFG_CLASS_CODE + 2] = cc_bytes[2];
        data[CFG_HEADER_TYPE] = 0x00;
        // Status: capabilities list not present
        data[CFG_STATUS] = 0x00;
        data[CFG_STATUS + 1] = 0x00;
        Self { data }
    }

    pub fn read_u8(&self, offset: usize) -> u8 {
        if offset < CONFIG_SPACE_SIZE {
            self.data[offset]
        } else {
            0xFF
        }
    }

    pub fn read_u16(&self, offset: usize) -> u16 {
        if offset + 1 < CONFIG_SPACE_SIZE {
            u16::from_le_bytes([self.data[offset], self.data[offset + 1]])
        } else {
            0xFFFF
        }
    }

    pub fn read_u32(&self, offset: usize) -> u32 {
        if offset + 3 < CONFIG_SPACE_SIZE {
            u32::from_le_bytes([
                self.data[offset],
                self.data[offset + 1],
                self.data[offset + 2],
                self.data[offset + 3],
            ])
        } else {
            0xFFFF_FFFF
        }
    }

    pub fn write_u8(&mut self, offset: usize, val: u8) {
        if offset < CONFIG_SPACE_SIZE && self.is_writable(offset) {
            self.data[offset] = val;
        }
    }

    pub fn write_u16(&mut self, offset: usize, val: u16) {
        if offset + 1 < CONFIG_SPACE_SIZE && self.is_writable(offset) {
            self.data[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
        }
    }

    pub fn write_u32(&mut self, offset: usize, val: u32) {
        if offset + 3 < CONFIG_SPACE_SIZE && self.is_writable(offset) {
            self.data[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
        }
    }

    pub fn set_bar(&mut self, index: usize, val: u32) {
        if index < BAR_COUNT {
            let off = CFG_BAR0 + index * 4;
            self.data[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
    }

    pub fn bar(&self, index: usize) -> u32 {
        if index < BAR_COUNT {
            self.read_u32(CFG_BAR0 + index * 4)
        } else {
            0
        }
    }

    fn is_writable(&self, offset: usize) -> bool {
        !matches!(
            offset,
            CFG_VENDOR_ID
                | 0x01
                | CFG_DEVICE_ID
                | 0x03
                | CFG_REVISION
                | CFG_CLASS_CODE
                | 0x0A
                | 0x0B
                | CFG_HEADER_TYPE
        )
    }
}

/// A PCIe BAR: maps a device memory region into the system address space.
pub struct PcieBar {
    pub index: u8,
    pub base: u64,
    pub size: u64,
    pub target: Arc<dyn MemTarget>,
}

/// PCIe device descriptor with BDF address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Bdf {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

impl Bdf {
    pub fn new(bus: u8, device: u8, function: u8) -> Self {
        Self {
            bus,
            device,
            function,
        }
    }

    pub fn ecam_offset(&self) -> u64 {
        ((self.bus as u64) << 20) | ((self.device as u64) << 15) | ((self.function as u64) << 12)
    }
}

impl std::fmt::Display for Bdf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

/// Trait for PCIe endpoint devices.
pub trait PcieDevice: Send + Sync {
    fn vendor_id(&self) -> u16;
    fn device_id(&self) -> u16;
    fn class_code(&self) -> u32;
    fn bdf(&self) -> Bdf;
    fn bars(&self) -> &[PcieBar];
    fn config_read(&self, offset: usize) -> u32;
    fn config_write(&mut self, offset: usize, val: u32);
}

/// A PCIe endpoint wrapping MemTargets as BARs.
pub struct PcieEndpoint {
    bdf: Bdf,
    config: PcieConfigSpace,
    bars: Vec<PcieBar>,
}

impl PcieEndpoint {
    pub fn new(bdf: Bdf, vendor_id: u16, device_id: u16, class_code: u32) -> Self {
        let config = PcieConfigSpace::new(vendor_id, device_id, class_code);
        Self {
            bdf,
            config,
            bars: Vec::new(),
        }
    }

    pub fn add_bar(&mut self, index: u8, base: u64, size: u64, target: Arc<dyn MemTarget>) {
        self.config.set_bar(index as usize, base as u32);
        self.bars.push(PcieBar {
            index,
            base,
            size,
            target,
        });
    }
}

impl PcieDevice for PcieEndpoint {
    fn vendor_id(&self) -> u16 {
        self.config.read_u16(CFG_VENDOR_ID)
    }
    fn device_id(&self) -> u16 {
        self.config.read_u16(CFG_DEVICE_ID)
    }
    fn class_code(&self) -> u32 {
        let b0 = self.config.read_u8(CFG_CLASS_CODE) as u32;
        let b1 = self.config.read_u8(CFG_CLASS_CODE + 1) as u32;
        let b2 = self.config.read_u8(CFG_CLASS_CODE + 2) as u32;
        b0 | (b1 << 8) | (b2 << 16)
    }
    fn bdf(&self) -> Bdf {
        self.bdf
    }
    fn bars(&self) -> &[PcieBar] {
        &self.bars
    }
    fn config_read(&self, offset: usize) -> u32 {
        self.config.read_u32(offset & 0xFC)
    }
    fn config_write(&mut self, offset: usize, val: u32) {
        self.config.write_u32(offset & 0xFC, val);
    }
}

/// PCIe Root Complex — holds devices, routes ECAM config and BAR memory transactions.
///
/// ECAM layout: ecam_base + (bus << 20 | device << 15 | function << 12 | reg_offset)
/// Each function gets a 4 KiB config window.
pub struct PcieRootComplex {
    id: UnitId,
    ecam_base: u64,
    ecam_size: u64,
    devices: RwLock<Vec<Box<dyn PcieDevice>>>,
}

impl PcieRootComplex {
    pub fn new(id: &str, ecam_base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            ecam_base,
            ecam_size: 0x0100_0000, // 256 buses × 32 devices × 8 functions × 4 KiB = 256 MiB
            devices: RwLock::new(Vec::new()),
        }
    }

    pub fn with_ecam_size(mut self, size: u64) -> Self {
        self.ecam_size = size;
        self
    }

    pub fn attach(&self, dev: Box<dyn PcieDevice>) {
        self.devices.write_or_recover().push(dev);
    }

    pub fn device_count(&self) -> usize {
        self.devices.read_or_recover().len()
    }

    pub fn map_bars(&self, bus: &mut MemBus) -> OmniResult<()> {
        let devs = self.devices.read_or_recover();
        for dev in devs.iter() {
            for bar in dev.bars() {
                bus.map(bar.target.clone(), bar.base, MemAttrs::rw(), None)?;
            }
        }
        Ok(())
    }

    pub fn config_read_bdf(&self, bdf: Bdf, offset: usize) -> u32 {
        let devs = self.devices.read_or_recover();
        devs.iter()
            .find(|d| d.bdf() == bdf)
            .map(|d| d.config_read(offset))
            .unwrap_or(0xFFFF_FFFF)
    }

    pub fn config_write_bdf(&self, bdf: Bdf, offset: usize, val: u32) {
        let mut devs = self.devices.write_or_recover();
        if let Some(dev) = devs.iter_mut().find(|d| d.bdf() == bdf) {
            dev.config_write(offset, val);
        }
    }

    fn decode_ecam(&self, offset: u64) -> (Bdf, usize) {
        let bus = ((offset >> 20) & 0xFF) as u8;
        let device = ((offset >> 15) & 0x1F) as u8;
        let function = ((offset >> 12) & 0x07) as u8;
        let reg = (offset & 0xFFF) as usize;
        (Bdf::new(bus, device, function), reg)
    }
}

impl Unit for PcieRootComplex {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "pcie-rc"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE
    }
    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }
    fn reset(&mut self) -> OmniResult<()> {
        Ok(())
    }
}

impl MemTarget for PcieRootComplex {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.ecam_base
    }
    fn size(&self) -> u64 {
        self.ecam_size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let (bdf, reg) = self.decode_ecam(offset);
        let devs = self.devices.read_or_recover();
        let val = devs
            .iter()
            .find(|d| d.bdf() == bdf)
            .map(|d| match size {
                MemAccessSize::U8 => {
                    let dword = d.config_read(reg & 0xFC);
                    let shift = (reg & 3) * 8;
                    ((dword >> shift) & 0xFF) as u64
                }
                MemAccessSize::U16 => {
                    let dword = d.config_read(reg & 0xFC);
                    let shift = (reg & 2) * 8;
                    ((dword >> shift) & 0xFFFF) as u64
                }
                _ => d.config_read(reg) as u64,
            })
            .unwrap_or(match size {
                MemAccessSize::U8 => 0xFF,
                MemAccessSize::U16 => 0xFFFF,
                _ => 0xFFFF_FFFF,
            });
        Ok(val)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        let (bdf, reg) = self.decode_ecam(offset);
        let mut devs = self.devices.write_or_recover();
        if let Some(dev) = devs.iter_mut().find(|d| d.bdf() == bdf) {
            match size {
                MemAccessSize::U8 => {
                    let cur = dev.config_read(reg & 0xFC);
                    let shift = (reg & 3) * 8;
                    let mask = !(0xFF << shift);
                    dev.config_write(reg & 0xFC, (cur & mask) | ((val as u32 & 0xFF) << shift));
                }
                MemAccessSize::U16 => {
                    let cur = dev.config_read(reg & 0xFC);
                    let shift = (reg & 2) * 8;
                    let mask = !(0xFFFF << shift);
                    dev.config_write(reg & 0xFC, (cur & mask) | ((val as u32 & 0xFFFF) << shift));
                }
                _ => {
                    dev.config_write(reg, val as u32);
                }
            }
        }
        Ok(())
    }
}
