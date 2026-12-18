//! Modern virtio-pci transport and split-virtqueue engine.
//!
//! A single 16 KiB MMIO BAR holds the common/notify/ISR/device configuration
//! regions and the MSI-X table. Queues use the split-ring layout; the device
//! reads and writes descriptor rings through [`GuestMem`] and signals
//! completions through [`MsiSender`].

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_kit::rhetsim_core::irq::{IrqLine, MsiDesc, MsiSender};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_pci::{PciConfig, PciFunction, PciHost};
pub use rhetsim_virtio_api::{
    BackendStats, VirtioBackend, VirtioBackendFactory, VirtioDesc, VirtioPciFunction,
    VIRTIO_F_VERSION_1, VIRTIO_NET_F_MAC,
};
use std::sync::{Arc, Mutex};

const VIRTIO_VENDOR_ID: u16 = 0x1af4;
const VIRTIO_PCI_DEVICE_BASE: u16 = 0x1040;

const BAR_SIZE: u32 = 0x4000;
const COMMON_OFFSET: u64 = 0x0000;
const NOTIFY_OFFSET: u64 = 0x1000;
const ISR_OFFSET: u64 = 0x2000;
const DEVICE_OFFSET: u64 = 0x2100;
const MSIX_TABLE_OFFSET: u64 = 0x3000;
const MSIX_PBA_OFFSET: u64 = 0x3800;
const MSIX_TABLE_ENTRIES: usize = 4;

const VIRTIO_MSI_NO_VECTOR: u16 = 0xffff;
const QUEUE_SIZE: u16 = 128;

struct Queue {
    size: u16,
    desc: u64,
    driver: u64,
    device: u64,
    ready: bool,
    last_avail: u16,
    msix_vector: u16,
}

impl Queue {
    fn new() -> Self {
        Self {
            size: QUEUE_SIZE,
            desc: 0,
            driver: 0,
            device: 0,
            ready: false,
            last_avail: 0,
            msix_vector: VIRTIO_MSI_NO_VECTOR,
        }
    }
}

struct CommonCfg {
    device_feature_select: u32,
    driver_feature_select: u32,
    driver_features: u64,
    msix_config: u16,
    status: u8,
    queue_select: u16,
}

#[derive(Clone, Copy, Default)]
struct MsixEntry {
    address: u64,
    data: u32,
    control: u32,
}

pub struct VirtioPci {
    bdf: (u8, u8, u8),
    config: PciConfig,
    backend: Box<dyn VirtioBackend>,
    /// MSI-X pending bits: a masked or unaddressed vector sets its bit;
    /// clearing the mask (or writing the PBA) replays the interrupt.
    msix_pending: u64,
    mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
    common: CommonCfg,
    queues: Vec<Queue>,
    isr: u8,
    msix_table: [MsixEntry; MSIX_TABLE_ENTRIES],
    /// GSI currently asserted through the legacy INTx line.
    intx_line: Option<u32>,
    /// Direct level-triggered INTx line (RISC-V PLIC, tests).
    intx: Option<IrqLine>,
}

impl VirtioPci {
    pub fn new(
        bdf: (u8, u8, u8),
        backend: Box<dyn VirtioBackend>,
        mem: Arc<dyn GuestMem>,
        msi: Arc<dyn MsiSender>,
    ) -> Self {
        let device_id = VIRTIO_PCI_DEVICE_BASE + backend.device_type();
        // Modern virtio-pci devices use a 64-bit memory BAR.
        let mut config = PciConfig::new_64(
            VIRTIO_VENDOR_ID,
            device_id,
            1,
            backend.class_code(),
            BAR_SIZE,
        );
        {
            let data = config.data_mut();
            data[0x3c] = 16u8.wrapping_add(bdf.1); // Interrupt Line (DSDT _PRT GSI)
            data[0x3d] = 0x01; // Interrupt Pin: INTA#
            data[0x06] |= 0x10; // status: capabilities list
            data[0x34] = 0x40; // capability pointer
                               // Non-transitional virtio-pci: the subsystem ID carries the
                               // device type (0x40 + type). UEFI's Virtio10 driver requires it.
            data[0x2c..0x2e].copy_from_slice(&VIRTIO_VENDOR_ID.to_le_bytes());
            data[0x2e..0x30].copy_from_slice(&(0x40u16 + backend.device_type()).to_le_bytes());
            // MSI-X capability (0x40): four vectors, table in BAR0.
            data[0x40] = 0x11;
            data[0x41] = 0x50;
            data[0x42] = (MSIX_TABLE_ENTRIES as u8).wrapping_sub(1); // table size - 1
            data[0x43] = 0x00;
            data[0x44..0x48].copy_from_slice(&((MSIX_TABLE_OFFSET as u32) & !0x7).to_le_bytes());
            data[0x48..0x4c].copy_from_slice(&((MSIX_PBA_OFFSET as u32) & !0x7).to_le_bytes());
            // Vendor capabilities: common, notify, ISR, device config.
            vendor_cap(data, 0x50, 0x60, 1, COMMON_OFFSET, 0x38);
            notify_cap(data, 0x60, 0x74);
            vendor_cap(data, 0x74, 0x84, 3, ISR_OFFSET, 1);
            vendor_cap(data, 0x84, 0xa0, 4, DEVICE_OFFSET, 0x100);
            // PCIe capability: version 2, endpoint, link up at 5 GT/s x1.
            data[0xa0] = 0x10;
            data[0xa1] = 0x00;
            data[0xa2] = 0x02;
            data[0xac..0xb0].copy_from_slice(&0x12u32.to_le_bytes());
            data[0xb2..0xb4].copy_from_slice(&0x2012u16.to_le_bytes());
        }
        let num_queues = backend.num_queues();
        Self {
            bdf,
            config,
            backend,
            mem,
            msi,
            common: CommonCfg {
                device_feature_select: 0,
                driver_feature_select: 0,
                driver_features: 0,
                msix_config: VIRTIO_MSI_NO_VECTOR,
                status: 0,
                queue_select: 0,
            },
            queues: (0..num_queues).map(|_| Queue::new()).collect(),
            isr: 0,
            msix_table: [MsixEntry::default(); MSIX_TABLE_ENTRIES],
            msix_pending: 0,
            intx_line: None,
            intx: None,
        }
    }

    /// Route INTx to a level-triggered line (for example a PLIC source)
    /// instead of the machine-specific `MsiSender::set_irq_line` path.
    pub fn set_intx_line(&mut self, line: IrqLine) {
        self.intx = Some(line);
    }

    /// Set the legacy INTx Interrupt Line register (the `_PRT` GSI).
    pub fn set_interrupt_line(&mut self, line: u8) {
        self.config.data_mut()[0x3c] = line;
    }

    /// Mark this function as part of a multifunction device.
    pub fn set_multifunction(&mut self) {
        self.config.set_multifunction();
    }

    /// Reset device state after a PCI function-level reset (FLR).
    ///
    /// Queues, negotiated features and the ISR return to their power-on
    /// state; configuration space (including the MSI-X table in BAR0) is
    /// kept for the driver to reprogram.
    pub fn reset_vf(&mut self) {
        self.reset_device();
    }

    /// Reset device and guest-visible config state across a slot power cycle.
    pub fn reset_slot(&mut self) {
        self.reset_device();
        self.config.reset_for_slot();
        self.msix_table = [MsixEntry::default(); MSIX_TABLE_ENTRIES];
        self.msix_pending = 0;
        self.common = CommonCfg {
            device_feature_select: 0,
            driver_feature_select: 0,
            driver_features: 0,
            msix_config: VIRTIO_MSI_NO_VECTOR,
            status: 0,
            queue_select: 0,
        };
        self.isr = 0;
    }

    /// Data-plane counters reported by the backend, if it exposes any.
    pub fn backend_stats(&self) -> Option<BackendStats> {
        self.backend.stats()
    }

    fn reset_device(&mut self) {
        self.clear_intx();
        for queue in &mut self.queues {
            *queue = Queue::new();
        }
        self.common.status = 0;
        self.common.driver_features = 0;
        self.isr = 0;
        self.backend.reset();
    }

    fn selected_queue(&self) -> Option<&Queue> {
        self.queues.get(self.common.queue_select as usize)
    }

    fn common_read_byte(&self, offset: u64) -> u8 {
        let features = self.backend.features();
        let queue = self.selected_queue();
        match offset {
            0x00..=0x03 => byte_u32(self.common.device_feature_select, offset, 0),
            0x04..=0x07 => {
                let value = match self.common.device_feature_select {
                    0 => features as u32,
                    1 => (features >> 32) as u32,
                    _ => 0,
                };
                byte_u32(value, offset, 4)
            }
            0x08..=0x0b => byte_u32(self.common.driver_feature_select, offset, 8),
            0x0c..=0x0f => {
                let value = match self.common.driver_feature_select {
                    0 => self.common.driver_features as u32,
                    1 => (self.common.driver_features >> 32) as u32,
                    _ => 0,
                };
                byte_u32(value, offset, 0x0c)
            }
            0x10..=0x11 => byte_u16(self.common.msix_config, offset, 0x10),
            0x12..=0x13 => byte_u16(self.backend.num_queues(), offset, 0x12),
            0x14 => self.common.status,
            0x15 => 0,
            0x16..=0x17 => byte_u16(self.common.queue_select, offset, 0x16),
            0x18..=0x19 => queue.map_or(0, |queue| byte_u16(queue.size, offset, 0x18)),
            0x1a..=0x1b => queue.map_or(0, |queue| byte_u16(queue.msix_vector, offset, 0x1a)),
            0x1c..=0x1d => queue.map_or(0, |queue| byte_u16(u16::from(queue.ready), offset, 0x1c)),
            0x1e..=0x1f => queue.map_or(0, |_| byte_u16(self.common.queue_select, offset, 0x1e)),
            0x20..=0x27 => queue.map_or(0, |queue| byte_u64(queue.desc, offset, 0x20)),
            0x28..=0x2f => queue.map_or(0, |queue| byte_u64(queue.driver, offset, 0x28)),
            0x30..=0x37 => queue.map_or(0, |queue| byte_u64(queue.device, offset, 0x30)),
            _ => 0,
        }
    }

    fn common_write_byte(&mut self, offset: u64, byte: u8) {
        match offset {
            0x00..=0x03 => set_u32(&mut self.common.device_feature_select, offset, 0, byte),
            0x08..=0x0b => set_u32(&mut self.common.driver_feature_select, offset, 8, byte),
            0x0c..=0x0f => {
                let base = match self.common.driver_feature_select {
                    0 => 0,
                    1 => 32,
                    _ => return,
                };
                let shift = base + (offset - 0x0c) as u32 * 8;
                let mask = 0xffu64 << shift;
                self.common.driver_features =
                    (self.common.driver_features & !mask) | ((byte as u64) << shift);
            }
            0x10..=0x11 => set_u16(&mut self.common.msix_config, offset, 0x10, byte),
            0x14 => {
                self.common.status = byte;
                if byte == 0 {
                    self.reset_device();
                }
            }
            0x16..=0x17 => set_u16(&mut self.common.queue_select, offset, 0x16, byte),
            0x18..=0x19 => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    // The driver picks the ring size before enabling the
                    // queue; vDPA transports may choose a larger size than
                    // the default.
                    if !queue.ready {
                        set_u16(&mut queue.size, offset, 0x18, byte);
                    }
                }
            }
            0x1a..=0x1b => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    set_u16(&mut queue.msix_vector, offset, 0x1a, byte);
                }
            }
            0x1c => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    queue.ready = byte != 0;
                }
            }
            0x20..=0x27 => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    set_u64(&mut queue.desc, offset, 0x20, byte);
                }
            }
            0x28..=0x2f => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    set_u64(&mut queue.driver, offset, 0x28, byte);
                }
            }
            0x30..=0x37 => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    set_u64(&mut queue.device, offset, 0x30, byte);
                }
            }
            _ => {}
        }
    }

    fn process_queue(&mut self, index: u16) {
        if !self.backend.handles_queue(index) {
            return;
        }
        let (size, desc, avail, used, last) = match self.queues.get(index as usize) {
            Some(queue) if queue.ready && queue.size != 0 => (
                queue.size,
                queue.desc,
                queue.driver,
                queue.device,
                queue.last_avail,
            ),
            _ => return,
        };
        let (last, processed) = crate::virtqueue::process_available(
            self.backend.as_mut(),
            self.mem.as_ref(),
            index,
            size,
            desc,
            avail,
            used,
            last,
        );
        if let Some(queue) = self.queues.get_mut(index as usize) {
            queue.last_avail = last;
        }
        if processed {
            self.isr |= 1;
            let vector = self
                .queues
                .get(index as usize)
                .map(|queue| queue.msix_vector)
                .unwrap_or(VIRTIO_MSI_NO_VECTOR);
            self.signal_vector(vector);
        }
    }

    fn signal_vector(&mut self, vector: u16) {
        if !self.config.msix_enabled() {
            self.assert_intx();
            return;
        }
        if vector == VIRTIO_MSI_NO_VECTOR {
            // The driver did not request an interrupt for this queue (for
            // example the virtio-iommu request queue is polled). Do not fall
            // back to vector 0: that is the config vector.
            return;
        }
        let entry = match self.msix_table.get(vector as usize) {
            Some(entry) => *entry,
            None => return,
        };
        if entry.control & 1 != 0 || entry.address == 0 {
            // Masked or unaddressed: hold the interrupt as pending instead of
            // dropping it; unmasking replays it.
            self.msix_pending |= 1 << vector;
            return;
        }
        if self
            .msi
            .send_msi(&MsiDesc {
                addr: entry.address,
                data: entry.data,
                vector: u32::from(vector),
            })
            .is_err()
        {
            self.msix_pending |= 1 << vector;
        }
    }

    /// Replay every pending MSI-X interrupt whose entry is unmasked and
    /// addressed. Callers invoke this after a table write or PBA write.
    fn replay_msix_pending(&mut self) {
        let mut pending = self.msix_pending;
        for (index, entry) in self.msix_table.iter().enumerate() {
            let bit = 1u64 << index;
            if pending & bit == 0 {
                continue;
            }
            if entry.control & 1 != 0 || entry.address == 0 {
                continue;
            }
            if self
                .msi
                .send_msi(&MsiDesc {
                    addr: entry.address,
                    data: entry.data,
                    vector: index as u32,
                })
                .is_ok()
            {
                pending &= !bit;
            }
        }
        self.msix_pending = pending;
    }

    /// MSI-X PBA byte read: pending bit N is bit (N % 8) of byte (N / 8).
    fn pba_read_byte(&self, offset: u64) -> u8 {
        let byte = (offset / 8) as usize;
        if byte >= 8 {
            return 0;
        }
        (self.msix_pending >> (byte * 8)) as u8
    }

    /// MSI-X PBA byte write: a 1 bit clears the pending bit (spec behavior),
    /// then any unmasked pending entries replay.
    fn pba_write_byte(&mut self, offset: u64, value: u8) {
        let byte = (offset / 8) as usize;
        if byte >= 8 {
            return;
        }
        self.msix_pending &= !(u64::from(value) << (byte * 8));
        self.replay_msix_pending();
    }

    /// Assert the legacy INTx line using the GSI the guest programmed into the
    /// Interrupt Line register.
    fn assert_intx(&mut self) {
        if let Some(line) = &self.intx {
            let _ = line.raise();
            return;
        }
        if self.intx_line.is_some() {
            return;
        }
        let pin = self.config.read(0x3d, 1) as u8;
        let line = self.config.read(0x3c, 1) as u8;
        if std::env::var_os("RHETSIM_INTX_DEBUG").is_some() {
            eprintln!(
                "virtio-intx assert bdf={:?} pin={pin} line={line}",
                self.bdf
            );
        }
        if pin == 0 || line == 0 || line == 0xff {
            return;
        }
        let gsi = u32::from(line);
        if self.msi.set_irq_line(gsi, true).is_ok() {
            self.intx_line = Some(gsi);
        }
    }

    /// Deassert INTx; the guest acknowledges it by reading the ISR.
    fn clear_intx(&mut self) {
        if let Some(line) = &self.intx {
            let _ = line.lower();
            return;
        }
        if let Some(gsi) = self.intx_line.take() {
            if std::env::var_os("RHETSIM_INTX_DEBUG").is_some() {
                eprintln!("virtio-intx clear bdf={:?} gsi={gsi}", self.bdf);
            }
            let _ = self.msi.set_irq_line(gsi, false);
        }
    }

    fn msix_read_byte(&self, offset: u64) -> u8 {
        let index = (offset / 16) as usize;
        if index >= self.msix_table.len() {
            return 0;
        }
        let field = (offset % 16) as usize;
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&self.msix_table[index].address.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.msix_table[index].data.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.msix_table[index].control.to_le_bytes());
        bytes[field]
    }

    fn msix_write_byte(&mut self, offset: u64, byte: u8) {
        let index = (offset / 16) as usize;
        if index >= self.msix_table.len() {
            return;
        }
        let field = (offset % 16) as usize;
        let entry = &mut self.msix_table[index];
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&entry.address.to_le_bytes());
        bytes[8..12].copy_from_slice(&entry.data.to_le_bytes());
        bytes[12..16].copy_from_slice(&entry.control.to_le_bytes());
        bytes[field] = byte;
        entry.address = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
        entry.data = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        entry.control = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        self.replay_msix_pending();
    }
}

impl VirtioPciFunction for VirtioPci {
    fn set_multifunction(&mut self) {
        VirtioPci::set_multifunction(self);
    }

    fn set_interrupt_line(&mut self, line: u8) {
        VirtioPci::set_interrupt_line(self, line);
    }

    fn reset_vf(&mut self) {
        VirtioPci::reset_vf(self);
    }

    fn backend_stats(&self) -> Option<BackendStats> {
        VirtioPci::backend_stats(self)
    }
}

impl PciFunction for VirtioPci {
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
        (base != 0).then_some((base, u64::from(BAR_SIZE)))
    }

    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool {
        for (index, byte) in data.iter_mut().enumerate() {
            let address = offset + index as u64;
            *byte = if address < NOTIFY_OFFSET {
                self.common_read_byte(address)
            } else if (NOTIFY_OFFSET..ISR_OFFSET).contains(&address) {
                0
            } else if (ISR_OFFSET..ISR_OFFSET + 8).contains(&address) {
                if address == ISR_OFFSET {
                    let value = self.isr;
                    self.isr = 0;
                    self.clear_intx();
                    value
                } else {
                    0
                }
            } else if (DEVICE_OFFSET..DEVICE_OFFSET + 0x100).contains(&address) {
                self.backend.config_read(address - DEVICE_OFFSET)
            } else if (MSIX_TABLE_OFFSET..MSIX_PBA_OFFSET).contains(&address) {
                self.msix_read_byte(address - MSIX_TABLE_OFFSET)
            } else if (MSIX_PBA_OFFSET..MSIX_PBA_OFFSET + 0x800).contains(&address) {
                self.pba_read_byte(address - MSIX_PBA_OFFSET)
            } else {
                0
            };
        }
        true
    }

    fn poll_rx(&mut self) {
        if let Some(queue) = self.backend.rx_queue() {
            self.process_queue(queue);
        }
    }

    fn mmio_write(&mut self, offset: u64, data: &[u8]) -> bool {
        if (NOTIFY_OFFSET..ISR_OFFSET).contains(&offset) {
            let queue = ((offset - NOTIFY_OFFSET) / 4) as u16;
            self.process_queue(queue);
            // A device may have produced a packet for another queue as a side
            // effect (virtio-net loopback does this on TX); poll the others.
            for other in 0..self.queues.len() as u16 {
                if other != queue {
                    self.process_queue(other);
                }
            }
            return true;
        }
        if (MSIX_TABLE_OFFSET..MSIX_PBA_OFFSET).contains(&offset) {
            for (index, byte) in data.iter().enumerate() {
                self.msix_write_byte(offset + index as u64 - MSIX_TABLE_OFFSET, *byte);
            }
            return true;
        }
        if (MSIX_PBA_OFFSET..MSIX_PBA_OFFSET + 0x800).contains(&offset) {
            for (index, byte) in data.iter().enumerate() {
                self.pba_write_byte(offset + index as u64 - MSIX_PBA_OFFSET, *byte);
            }
            return true;
        }
        if offset < NOTIFY_OFFSET {
            for (index, byte) in data.iter().enumerate() {
                self.common_write_byte(offset + index as u64, *byte);
            }
        }
        true
    }
}

fn vendor_cap(
    data: &mut [u8],
    offset: usize,
    next: u8,
    cfg_type: u8,
    bar_offset: u64,
    length: u32,
) {
    data[offset] = 0x09;
    data[offset + 1] = next;
    data[offset + 2] = 16;
    data[offset + 3] = cfg_type;
    data[offset + 4] = 0; // BAR0
    data[offset + 8..offset + 12].copy_from_slice(&(bar_offset as u32).to_le_bytes());
    data[offset + 12..offset + 16].copy_from_slice(&length.to_le_bytes());
}

fn notify_cap(data: &mut [u8], offset: usize, next: u8) {
    vendor_cap(data, offset, next, 2, NOTIFY_OFFSET, 0x100);
    data[offset + 2] = 20; // includes notify_off_multiplier
    data[offset + 16..offset + 20].copy_from_slice(&4u32.to_le_bytes());
}

fn byte_u16(value: u16, offset: u64, base: u64) -> u8 {
    (value >> ((offset - base) * 8)) as u8
}

fn byte_u32(value: u32, offset: u64, base: u64) -> u8 {
    (value >> ((offset - base) * 8)) as u8
}

fn byte_u64(value: u64, offset: u64, base: u64) -> u8 {
    (value >> ((offset - base) * 8)) as u8
}

fn set_u16(field: &mut u16, offset: u64, base: u64, byte: u8) {
    let shift = ((offset - base) * 8) as u32;
    let mask = !(0xffu16 << shift);
    *field = (*field & mask) | ((byte as u16) << shift);
}

fn set_u32(field: &mut u32, offset: u64, base: u64, byte: u8) {
    let shift = ((offset - base) * 8) as u32;
    let mask = !(0xffu32 << shift);
    *field = (*field & mask) | ((byte as u32) << shift);
}

fn set_u64(field: &mut u64, offset: u64, base: u64, byte: u8) {
    let shift = ((offset - base) * 8) as u32;
    let mask = !(0xffu64 << shift);
    *field = (*field & mask) | ((byte as u64) << shift);
}

/// Catalog-built virtio-pci function attaching to a host bridge unit.
///
/// The component class supplies the backend; `Unit::realize` resolves the
/// host bridge handle, guest memory bus and INTx line from the generic
/// `RealizeCtx`, allocates the next BDF and attaches the function.
type LazyVirtioBackend = VirtioBackendFactory;

pub struct VirtioPciUnit {
    id: UnitId,
    kind: &'static str,
    host_id: String,
    backend: Mutex<Option<Box<dyn VirtioBackend>>>,
    lazy_backend: Mutex<Option<LazyVirtioBackend>>,
    iommu: Option<String>,
}

impl VirtioPciUnit {
    /// Create a function unit bound to `host_id`.
    pub fn new(
        id: &str,
        kind: &'static str,
        host_id: impl Into<String>,
        backend: Box<dyn VirtioBackend>,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            kind,
            host_id: host_id.into(),
            backend: Mutex::new(Some(backend)),
            lazy_backend: Mutex::new(None),
            iommu: None,
        }
    }

    /// Create a function unit whose backend is built at realize time with the
    /// host's RX kicker (network backends need the live wake-up callback).
    pub fn new_lazy(
        id: &str,
        kind: &'static str,
        host_id: impl Into<String>,
        factory: impl FnOnce(Arc<dyn crate::RxKicker>) -> OmniResult<Box<dyn VirtioBackend>>
            + Send
            + 'static,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            kind,
            host_id: host_id.into(),
            backend: Mutex::new(None),
            lazy_backend: Mutex::new(Some(Box::new(factory))),
            iommu: None,
        }
    }

    /// Create a lazy-backend unit from an already boxed factory.
    pub fn new_lazy_boxed(
        id: &str,
        kind: &'static str,
        host_id: impl Into<String>,
        factory: VirtioBackendFactory,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            kind,
            host_id: host_id.into(),
            backend: Mutex::new(None),
            lazy_backend: Mutex::new(Some(factory)),
            iommu: None,
        }
    }

    /// Route DMA through the named virtio-iommu unit when the host supports it.
    pub fn with_iommu(mut self, iommu: Option<String>) -> Self {
        self.iommu = iommu;
        self
    }

    fn take_backend(&self, kicker: Arc<dyn crate::RxKicker>) -> OmniResult<Box<dyn VirtioBackend>> {
        if let Some(backend) = self.backend.lock_or_recover().take() {
            return Ok(backend);
        }
        let factory =
            self.lazy_backend.lock_or_recover().take().ok_or_else(|| {
                OmniError::InvalidState("virtio-pci backend already consumed".into())
            })?;
        factory(kicker)
    }
}

impl Unit for VirtioPciUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        let handle = {
            let host_unit = ctx
                .registry
                .get(&UnitId::new(self.host_id.clone()))
                .ok_or_else(|| {
                    OmniError::UnitNotFound(format!(
                        "virtio-pci host unit '{}' for '{}'",
                        self.host_id, self.id
                    ))
                })?;
            let guard = host_unit.lock_or_recover();
            guard.shared_handle().ok_or_else(|| {
                OmniError::InvalidConfig(format!(
                    "virtio-pci host unit '{}' does not expose a PCI host handle",
                    self.host_id
                ))
            })?
        };
        if let Ok(virtio_host) = handle.clone().downcast::<crate::VirtioPciHostHandle>() {
            virtio_host.0.prepare_host_io();
            let kicker = virtio_host.0.rx_kicker();
            let backend = self.take_backend(kicker)?;
            let line = ctx.irq_router.get_line(self.id(), "irq")?;
            let dma_port = if self.iommu.is_some() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "virtio-pci unit '{}': iommu requires a boundary DmaPort",
                        self.id
                    ))
                })?;
                Some(DmaPortGuestMem::new(
                    lookup,
                    format!("{}.dma", self.id),
                    SecurityWorld::Normal,
                ))
            } else {
                None
            };
            virtio_host.0.attach_virtio_pci(
                self.id.as_str(),
                backend,
                &crate::VirtioPciAttach {
                    gsi: Some(line.irq_num),
                    iommu: self.iommu.clone(),
                    dma_port,
                },
            )?;
            return Ok(());
        }
        // A generic rhetsim-pci PciHost has no MSI-X routing and no IOMMU
        // translation path: attaching a virtio-pci function here would
        // silently drop every completion interrupt (NullMsiSender) and bypass
        // the translation domain. Refuse instead of degrading silently.
        if handle.clone().downcast::<Mutex<PciHost>>().is_ok() {
            return Err(OmniError::InvalidConfig(format!(
                "virtio-pci unit '{}': host '{}' is a generic PciHost with no MSI-X                  routing or IOMMU translation; use a VirtioPciHost host (x86-kvm) or                  virtio-mmio",
                self.id, self.host_id
            )));
        }
        Err(OmniError::InvalidConfig(format!(
            "virtio-pci host unit '{}' is neither a VirtioPciHost nor a PCI host bridge",
            self.host_id
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::error::OmniError;
    use rhetsim_pci::PciHost;
    use std::any::Any;
    use std::sync::Mutex;

    struct TestMem {
        data: Mutex<Vec<u8>>,
    }

    impl TestMem {
        fn new(size: usize) -> Self {
            Self {
                data: Mutex::new(vec![0; size]),
            }
        }
    }

    impl GuestMem for TestMem {
        fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
            let data = self.data.lock().unwrap();
            let start = addr as usize;
            let end = start
                .checked_add(len)
                .ok_or_else(|| OmniError::InvalidConfig("guest read overflow".into()))?;
            data.get(start..end)
                .map(|slice| slice.to_vec())
                .ok_or(OmniError::AddressNotMapped(addr))
        }

        fn write_guest(&self, addr: u64, bytes: &[u8]) -> OmniResult<()> {
            let mut data = self.data.lock().unwrap();
            let start = addr as usize;
            let end = start
                .checked_add(bytes.len())
                .ok_or_else(|| OmniError::InvalidConfig("guest write overflow".into()))?;
            let slice = data
                .get_mut(start..end)
                .ok_or(OmniError::AddressNotMapped(addr))?;
            slice.copy_from_slice(bytes);
            Ok(())
        }
    }

    struct NoMsi;

    impl MsiSender for NoMsi {
        fn send_msi(&self, _desc: &MsiDesc) -> OmniResult<()> {
            Ok(())
        }
    }

    struct TestBackend;

    impl VirtioBackend for TestBackend {
        fn device_type(&self) -> u16 {
            2
        }

        fn class_code(&self) -> u32 {
            0x0001_0000
        }

        fn features(&self) -> u64 {
            VIRTIO_F_VERSION_1
        }

        fn num_queues(&self) -> u16 {
            1
        }

        fn config_read(&self, _offset: u64) -> u8 {
            0
        }

        fn handle(
            &mut self,
            _queue: u16,
            _chain: &[VirtioDesc],
            _mem: &dyn GuestMem,
        ) -> OmniResult<Option<u32>> {
            Ok(Some(0))
        }

        fn reset(&mut self) {}
    }

    fn make_device() -> VirtioPci {
        let mem: Arc<dyn GuestMem> = Arc::new(TestMem::new(0x1000));
        let msi: Arc<dyn MsiSender> = Arc::new(NoMsi);
        VirtioPci::new((0, 1, 0), Box::new(TestBackend), mem, msi)
    }

    /// Records every MSI-X delivery as (vector, data).
    #[derive(Default)]
    struct VecMsi {
        sends: Mutex<Vec<(u32, u32)>>,
    }

    impl MsiSender for VecMsi {
        fn send_msi(&self, desc: &MsiDesc) -> OmniResult<()> {
            self.sends.lock().unwrap().push((desc.vector, desc.data));
            Ok(())
        }
    }

    fn msix_device() -> (VirtioPci, Arc<VecMsi>) {
        let mem: Arc<dyn GuestMem> = Arc::new(TestMem::new(0x1000));
        let msi: Arc<VecMsi> = Arc::new(VecMsi::default());
        let mut dev = VirtioPci::new((0, 1, 0), Box::new(TestBackend), mem, msi.clone());
        // Enable MSI-X (control bit 15) and leave the global mask off.
        dev.config_write(0x42, 2, 0x8000);
        (dev, msi)
    }

    fn write_msix_entry(dev: &mut VirtioPci, index: u64, address: u64, data: u32, control: u32) {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&address.to_le_bytes());
        bytes[8..12].copy_from_slice(&data.to_le_bytes());
        bytes[12..16].copy_from_slice(&control.to_le_bytes());
        dev.mmio_write(MSIX_TABLE_OFFSET + index * 16, &bytes);
    }

    #[test]
    fn msix_vector_number_flows_into_the_msi_desc() {
        let (mut dev, msi) = msix_device();
        write_msix_entry(&mut dev, 1, 0xFEE0_0000, 0x40, 0);
        dev.signal_vector(1);
        assert_eq!(&*msi.sends.lock().unwrap(), &[(1, 0x40)]);
    }

    #[test]
    fn masked_vectors_pend_until_unmasked_then_replay() {
        let (mut dev, msi) = msix_device();
        // Masked entry: the interrupt is held, not dropped.
        write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 1);
        dev.signal_vector(0);
        assert!(msi.sends.lock().unwrap().is_empty(), "masked: no delivery");

        // PBA reports the pending bit.
        let mut pba = [0u8; 8];
        assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
        assert_eq!(pba[0] & 1, 1, "vector 0 pending");

        // Unmasking the entry replays the interrupt and clears pending.
        write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 0);
        assert_eq!(&*msi.sends.lock().unwrap(), &[(0, 0x30)]);
        let mut pba = [0u8; 8];
        assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
        assert_eq!(pba[0] & 1, 0, "pending cleared after replay");
    }

    #[test]
    fn pba_write_clears_pending_bits() {
        let (mut dev, msi) = msix_device();
        write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 1);
        dev.signal_vector(0);
        // Guest clears the pending bit through the PBA write.
        let mut clear = [0u8; 8];
        clear[0] = 1;
        assert!(dev.mmio_write(MSIX_PBA_OFFSET, &clear));
        let mut pba = [0u8; 8];
        assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
        assert_eq!(pba[0] & 1, 0);
        assert!(msi.sends.lock().unwrap().is_empty());
    }

    struct FakeHostUnit {
        id: UnitId,
        host: Arc<Mutex<PciHost>>,
    }

    impl rhetsim_kit::unit::Unit for FakeHostUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }
        fn kind(&self) -> &'static str {
            "fake-pci-host"
        }
        fn caps(&self) -> UnitCaps {
            UnitCaps::empty()
        }
        fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
            Some(Arc::clone(&self.host) as Arc<dyn Any + Send + Sync>)
        }
    }

    #[test]
    fn generic_pci_host_is_rejected_at_realize() {
        use rhetsim_kit::bus::irq_bus::IrqRouter;
        use rhetsim_kit::rhetsim_core::registry::UnitRegistry;
        use rhetsim_kit::unit::UnitId;

        let mut registry = UnitRegistry::new();
        let host = FakeHostUnit {
            id: UnitId::new("host0"),
            host: Arc::new(Mutex::new(PciHost::new())),
        };
        registry.register(Box::new(host));
        let mut router = IrqRouter::new();
        let mut ctx = RealizeCtx {
            mem_space: None,
            mem_bus: None,
            hart_id: None,
            dma_ports: None,
            translation_domains: None,
            irq_router: &mut router,
            registry: &registry,
            shared_providers: &[],
            shared_timers: &[],
            world: SecurityWorld::Normal,
        };
        let mut unit =
            VirtioPciUnit::new("dev0", "rhetsim-virtio-net", "host0", Box::new(TestBackend));
        let error = unit
            .realize(&mut ctx)
            .expect_err("generic host must be rejected");
        assert!(
            error.to_string().contains("generic PciHost"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn version_one_feature_select() {
        let mut dev = make_device();
        dev.common_write_byte(0x00, 1);
        assert_eq!(dev.common_read_byte(0x04), 1);
        assert_eq!(dev.common_read_byte(0x05), 0);
    }

    #[test]
    fn queue_size_is_writable_before_enable() {
        let mut dev = make_device();
        dev.common_write_byte(0x16, 0); // queue_select = 0
        dev.common_write_byte(0x18, 0x00);
        dev.common_write_byte(0x19, 0x01); // 256 entries
        assert_eq!(dev.common_read_byte(0x18), 0x00);
        assert_eq!(dev.common_read_byte(0x19), 0x01);

        dev.common_write_byte(0x1c, 1); // queue_enable
        dev.common_write_byte(0x19, 0); // ignored once the queue is active
        assert_eq!(dev.common_read_byte(0x19), 0x01);
    }

    #[test]
    fn pci_config_scan_finds_virtio_function() {
        let mut bus = PciHost::new();
        let bdf = bus.next_bdf().unwrap();
        let mem: Arc<dyn GuestMem> = Arc::new(TestMem::new(0x1000));
        let msi: Arc<dyn MsiSender> = Arc::new(NoMsi);
        bus.add_device(Box::new(VirtioPci::new(
            bdf,
            Box::new(TestBackend),
            mem,
            msi,
        )))
        .unwrap();
        assert!(bus.io_write(0xcf8, &0x8001_0000u32.to_le_bytes()));
        let mut data = [0u8; 4];
        assert!(bus.io_read(0xcfc, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0x1042_1af4);
    }

    #[derive(Default)]
    struct RecordingMsi {
        lines: Mutex<Vec<(u32, bool)>>,
    }

    impl MsiSender for RecordingMsi {
        fn send_msi(&self, _desc: &MsiDesc) -> OmniResult<()> {
            Ok(())
        }

        fn set_irq_line(&self, gsi: u32, level: bool) -> OmniResult<()> {
            self.lines.lock().unwrap().push((gsi, level));
            Ok(())
        }
    }

    #[test]
    fn intx_asserts_until_the_isr_is_read() {
        let recorder = Arc::new(RecordingMsi::default());
        let mem: Arc<dyn GuestMem> = Arc::new(TestMem::new(0x1000));
        let mut dev = VirtioPci::new((0, 1, 0), Box::new(TestBackend), mem, recorder.clone());
        assert_eq!(dev.config_read(0x3d, 1), 1); // INTA#
        dev.config_write(0x3c, 1, 17); // Interrupt Line = GSI 17
        dev.signal_vector(VIRTIO_MSI_NO_VECTOR);
        dev.signal_vector(VIRTIO_MSI_NO_VECTOR);
        assert_eq!(&*recorder.lines.lock().unwrap(), &[(17, true)]);

        let mut isr = [0u8; 1];
        assert!(dev.mmio_read(ISR_OFFSET, &mut isr));
        assert_eq!(&*recorder.lines.lock().unwrap(), &[(17, true), (17, false)]);
    }
}
