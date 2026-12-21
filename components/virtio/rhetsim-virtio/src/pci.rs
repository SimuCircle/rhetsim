//! Modern virtio-pci transport and split-virtqueue engine.
//!
//! A single 16 KiB MMIO BAR holds the common/notify/ISR/device configuration
//! regions and the MSI-X table. Queues use the split-ring layout; the device
//! reads and writes descriptor rings through [`GuestMem`] and signals
//! completions through [`MsiSender`].

use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_kit::rhetsim_core::irq::{IrqLine, MsiDesc, MsiSender};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{
    unit_capabilities, QuiesceStatus, RealizeCtx, SlotBinding, SlotEndpoint, Unit, UnitId,
    UnitPowerState,
};
use rhetsim_pci::{msix::MsixTable, PciConfig, PciFunction, PciHost};
use rhetsim_virtio_api::iommu::AccessPlatformBackend;
pub use rhetsim_virtio_api::{
    BackendStats, VirtioBackend, VirtioBackendFactory, VirtioDesc, VirtioPciFunction,
    VIRTIO_F_EVENT_IDX, VIRTIO_F_VERSION_1, VIRTIO_NET_F_MAC,
};
use std::sync::{Arc, Mutex};

const VIRTIO_VENDOR_ID: u16 = 0x1af4;
const VIRTIO_PCI_DEVICE_BASE: u16 = 0x1040;

const BAR_SIZE: u32 = 0x4000;
const COMMON_OFFSET: u64 = 0x0000;
const NOTIFY_OFFSET: u64 = 0x1000;
pub const ISR_OFFSET: u64 = 0x2000;
const DEVICE_OFFSET: u64 = 0x2100;
pub const MSIX_TABLE_OFFSET: u64 = 0x3000;
pub const MSIX_PBA_OFFSET: u64 = 0x3800;
const MSIX_TABLE_ENTRIES: usize = 4;

pub const VIRTIO_MSI_NO_VECTOR: u16 = 0xffff;
const QUEUE_SIZE: u16 = 128;

struct Queue {
    num_max: u16,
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
            num_max: QUEUE_SIZE,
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

pub struct VirtioPci {
    bdf: (u8, u8, u8),
    config: PciConfig,
    backend: Box<dyn VirtioBackend>,
    /// MSI-X table/PBA state; offsets are BAR-relative.
    msix: MsixTable,
    mem: Arc<dyn GuestMem>,
    msi: Arc<dyn MsiSender>,
    common: CommonCfg,
    queues: Vec<Queue>,
    isr: u8,
    /// Host-assigned legacy INTx GSI used for routing. Never read back from
    /// the guest-writable Interrupt Line configuration register.
    intx_gsi: Option<u32>,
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
        let msix = MsixTable::new(MSIX_TABLE_ENTRIES, MSIX_TABLE_OFFSET, MSIX_PBA_OFFSET);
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
        config
            .enable_flr(0xa0)
            .expect("virtio-pci PCIe capability at 0xa0 supports FLR");
        msix.write_capability(&mut config, 0x40, 0x50);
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
            msix,
            intx_gsi: None,
            intx_line: None,
            intx: None,
        }
    }

    /// Route INTx to a level-triggered line (for example a PLIC source)
    /// instead of the machine-specific `MsiSender::set_irq_line` path.
    pub fn set_intx_line(&mut self, line: IrqLine) {
        self.intx = Some(line);
    }

    /// Assign the host INTx GSI for routing and load it as the initial
    /// Interrupt Line register value (`_PRT` GSI).
    ///
    /// The Interrupt Line register stays guest-writable as required by PCI,
    /// but its value is never used to select the host interrupt line.
    pub fn set_interrupt_line(&mut self, line: u8) {
        self.config.data_mut()[0x3c] = line;
        self.intx_gsi = Some(u32::from(line));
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
        // FLR clears the PCI command register (including Memory Space Enable).
        self.config.data_mut()[0x04..0x06].fill(0);
    }

    /// Reset device and guest-visible config state across a slot power cycle.
    pub fn reset_slot(&mut self) {
        self.reset_device();
        self.config.reset_for_slot();
        self.msix.reset();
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
        self.common = CommonCfg {
            device_feature_select: 0,
            driver_feature_select: 0,
            driver_features: 0,
            msix_config: VIRTIO_MSI_NO_VECTOR,
            status: 0,
            queue_select: 0,
        };
        self.isr = 0;
        self.msix.clear_all_pending();
        self.backend.reset();
    }

    fn selected_queue(&self) -> Option<&Queue> {
        self.queues.get(self.common.queue_select as usize)
    }

    pub fn common_read_byte(&self, offset: u64) -> u8 {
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

    pub fn common_write_byte(&mut self, offset: u64, byte: u8) {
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
                if byte == 0 {
                    self.common.status = 0;
                    self.reset_device();
                } else {
                    let driver_features = self.common.driver_features;
                    self.common.status = rhetsim_virtio_api::apply_status_write(
                        self.backend.as_mut(),
                        driver_features,
                        byte,
                    );
                }
            }
            0x16..=0x17 => set_u16(&mut self.common.queue_select, offset, 0x16, byte),
            0x18..=0x19 => {
                let index = self.common.queue_select as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    // The driver picks a power-of-two ring size no larger
                    // than the queue maximum before enabling the queue.
                    if !queue.ready {
                        let mut candidate = queue.size;
                        set_u16(&mut candidate, offset, 0x18, byte);
                        if crate::virtqueue::valid_queue_size(candidate)
                            && candidate <= queue.num_max
                        {
                            queue.size = candidate;
                        }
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
                    queue.ready = byte != 0
                        && crate::virtqueue::valid_queue_size(queue.size)
                        && queue.size <= queue.num_max;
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
        if self.common.status
            & (rhetsim_virtio_api::VIRTIO_STATUS_FEATURES_OK
                | rhetsim_virtio_api::VIRTIO_STATUS_DRIVER_OK)
            != (rhetsim_virtio_api::VIRTIO_STATUS_FEATURES_OK
                | rhetsim_virtio_api::VIRTIO_STATUS_DRIVER_OK)
        {
            return;
        }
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
            crate::virtqueue::VirtQueueRings {
                queue_index: index,
                size,
                desc,
                avail,
                used,
            },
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

    pub fn signal_vector(&mut self, vector: u16) {
        if !self.config.msix_function_enabled() {
            self.assert_intx();
            return;
        }
        if vector == VIRTIO_MSI_NO_VECTOR {
            // The driver did not request an interrupt for this queue (for
            // example the virtio-iommu request queue is polled). Do not fall
            // back to vector 0: that is the config vector.
            return;
        }
        if vector as usize >= self.msix.vectors() {
            return;
        }
        if self.config.msix_function_masked() {
            // MSI-X enable is set but the PCI function mask (or mask-all) is
            // active: hold the interrupt as pending, never fall back to INTx.
            self.msix.set_pending(vector as usize);
            return;
        }
        let Some(entry) = self.msix.entry(vector as usize) else {
            return;
        };
        if entry.masked() || entry.address == 0 {
            // Masked or unaddressed: hold the interrupt as pending instead of
            // dropping it; unmasking replays it.
            self.msix.set_pending(vector as usize);
            return;
        }
        if self
            .msi
            .send_msi(&entry.descriptor(u32::from(vector)))
            .is_err()
        {
            self.msix.set_pending(vector as usize);
        }
    }

    /// Replay every pending MSI-X interrupt whose entry is unmasked and
    /// addressed. Callers invoke this after an MSI-X enable/unmask or a
    /// complete table entry update.
    fn replay_msix_pending(&mut self) {
        if !self.config.msix_enabled() {
            return;
        }
        let pending = self.msix.pending();
        for index in 0..self.msix.vectors() {
            let bit = 1u64 << index;
            if pending & bit == 0 {
                continue;
            }
            let Some(entry) = self.msix.entry(index) else {
                continue;
            };
            if entry.masked() || entry.address == 0 {
                continue;
            }
            if self.msi.send_msi(&entry.descriptor(index as u32)).is_ok() {
                self.msix.clear_pending(index);
            }
        }
    }

    /// Assert the legacy INTx line on the host-assigned GSI.
    fn assert_intx(&mut self) {
        if let Some(line) = &self.intx {
            let _ = line.raise();
            return;
        }
        if self.intx_line.is_some() {
            return;
        }
        let pin = self.config.read(0x3d, 1) as u8;
        let Some(gsi) = self.intx_gsi else {
            return;
        };
        if std::env::var_os("RHETSIM_INTX_DEBUG").is_some() {
            eprintln!("virtio-intx assert bdf={:?} pin={pin} gsi={gsi}", self.bdf);
        }
        if pin == 0 {
            return;
        }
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
        let control_range = 0x42..0x44;
        let touches_control = offset < control_range.end && offset + size > control_range.start;
        let old_control = self.config.msix_control();
        self.config.write(offset, size, value);
        if self.config.take_flr() {
            self.reset_device();
            self.config.data_mut()[0x04..0x06].fill(0);
        }
        if touches_control {
            // Message Control bits 10:0 are the read-only table size; only
            // the enable/function-mask bits (15:14) are guest-writable.
            let new_control = (self.config.msix_control() & 0xc000) | (old_control & 0x03ff);
            {
                let data = self.config.data_mut();
                data[0x42..0x44].copy_from_slice(&new_control.to_le_bytes());
            }
            let was_ready = old_control & 0x8000 != 0 && old_control & 0x4000 == 0;
            let now_ready = new_control & 0x8000 != 0 && new_control & 0x4000 == 0;
            if now_ready && !was_ready {
                self.replay_msix_pending();
            }
        }
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        let base = self.config.bar0_base();
        (base != 0).then_some((base, u64::from(BAR_SIZE)))
    }

    fn bar0_is_64(&self) -> bool {
        self.config.bar0_is_64()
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
                self.msix.read_table_byte(address - MSIX_TABLE_OFFSET)
            } else if (MSIX_PBA_OFFSET..MSIX_PBA_OFFSET + 0x800).contains(&address) {
                self.msix.read_pba_byte(address - MSIX_PBA_OFFSET)
            } else {
                0
            };
        }
        true
    }

    /// Poll host-side receive queues and any asynchronous backend completion.
    fn poll_rx(&mut self) {
        if let Some(queue) = self.backend.rx_queue() {
            self.process_queue(queue);
        }
        if self.backend.has_pending() {
            let queues = self.queues.len();
            for queue in 0..queues as u16 {
                self.process_queue(queue);
            }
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
            // Apply the whole access before any replay so a multi-byte or
            // spanning write can never trigger a half-written table entry.
            self.msix
                .write_table_bytes(offset - MSIX_TABLE_OFFSET, data);
            self.replay_msix_pending();
            return true;
        }
        if (MSIX_PBA_OFFSET..MSIX_PBA_OFFSET + 0x800).contains(&offset) {
            // PBA is read-only to the guest; pending bits clear only on delivery.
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
type SharedMsiCell = Arc<Mutex<Option<Arc<dyn MsiSender>>>>;

struct DeferredMsiSender {
    cell: SharedMsiCell,
}

impl MsiSender for DeferredMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
        let sender = self.cell.lock_or_recover().as_ref().map(Arc::clone);
        match sender {
            Some(sender) => sender.send_msi(desc),
            None => Ok(()),
        }
    }

    fn set_irq_line(&self, gsi: u32, level: bool) -> RhetResult<()> {
        let sender = self.cell.lock_or_recover().as_ref().map(Arc::clone);
        match sender {
            Some(sender) => sender.set_irq_line(gsi, level),
            None => Ok(()),
        }
    }
}

/// Thin `PciFunction` adapter over a shared slot-owned `VirtioPci`.
struct SharedVirtioPci {
    bdf: (u8, u8, u8),
    device: Arc<Mutex<VirtioPci>>,
}

impl PciFunction for SharedVirtioPci {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.device.lock_or_recover().config_read(offset, size)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        self.device
            .lock_or_recover()
            .config_write(offset, size, value);
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        self.device.lock_or_recover().bar0()
    }

    fn bar0_is_64(&self) -> bool {
        self.device.lock_or_recover().config.bar0_is_64()
    }

    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool {
        self.device.lock_or_recover().mmio_read(offset, data)
    }

    fn mmio_write(&mut self, offset: u64, data: &[u8]) -> bool {
        self.device.lock_or_recover().mmio_write(offset, data)
    }

    fn poll_rx(&mut self) {
        self.device.lock_or_recover().poll_rx();
    }
}

pub struct VirtioPciUnit {
    id: UnitId,
    kind: &'static str,
    host_id: String,
    backend: Mutex<Option<Box<dyn VirtioBackend>>>,
    lazy_backend: Mutex<Option<LazyVirtioBackend>>,
    iommu: Option<String>,
    irq_domain: Option<String>,
    stream_id: Option<u32>,
    slot_binding: Mutex<Option<SlotBinding>>,
    slot_device: Mutex<Option<Arc<Mutex<VirtioPci>>>>,
    slot_msi: SharedMsiCell,
    slot_attached: Mutex<bool>,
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
            irq_domain: None,
            stream_id: None,
            slot_binding: Mutex::new(None),
            slot_device: Mutex::new(None),
            slot_msi: Arc::new(Mutex::new(None)),
            slot_attached: Mutex::new(false),
        }
    }

    /// Create a function unit whose backend is built at realize time with the
    /// host's RX kicker (network backends need the live wake-up callback).
    pub fn new_lazy(
        id: &str,
        kind: &'static str,
        host_id: impl Into<String>,
        factory: impl FnOnce(Arc<dyn crate::RxKicker>) -> RhetResult<Box<dyn VirtioBackend>>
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
            irq_domain: None,
            stream_id: None,
            slot_binding: Mutex::new(None),
            slot_device: Mutex::new(None),
            slot_msi: Arc::new(Mutex::new(None)),
            slot_attached: Mutex::new(false),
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
            irq_domain: None,
            stream_id: None,
            slot_binding: Mutex::new(None),
            slot_device: Mutex::new(None),
            slot_msi: Arc::new(Mutex::new(None)),
            slot_attached: Mutex::new(false),
        }
    }

    /// Route DMA through the named virtio-iommu unit when the host supports it.
    pub fn with_iommu(mut self, iommu: Option<String>) -> Self {
        self.iommu = iommu;
        self
    }

    /// Route MSI/MSI-X through manifest IrqDomain `irq_domain` for `stream`.
    pub fn with_irq_route(mut self, irq_domain: Option<String>, stream_id: Option<u32>) -> Self {
        self.irq_domain = irq_domain;
        self.stream_id = stream_id;
        self
    }

    fn take_backend(&self, kicker: Arc<dyn crate::RxKicker>) -> RhetResult<Box<dyn VirtioBackend>> {
        if let Some(backend) = self.backend.lock_or_recover().take() {
            return Ok(backend);
        }
        let factory =
            self.lazy_backend.lock_or_recover().take().ok_or_else(|| {
                RhetError::InvalidState("virtio-pci backend already consumed".into())
            })?;
        factory(kicker)
    }

    fn realize_slot(&mut self, ctx: &mut RealizeCtx, binding: SlotBinding) -> RhetResult<()> {
        let bdf = binding.bdf.ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio-pci slot unit '{}' requires a fixed endpoint BDF",
                self.id
            ))
        })?;
        let backend = self.take_backend(Arc::new(crate::NullKicker))?;
        let mut identity_mem: Option<Arc<dyn GuestMem>> = None;
        let mem: Arc<dyn GuestMem> = if self.iommu.is_some() {
            let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "virtio-pci slot unit '{}': iommu requires a boundary DmaPort",
                    self.id
                ))
            })?;
            let bus = ctx.mem_bus.clone().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "virtio-pci slot unit '{}' requires a memory bus for DMA",
                    self.id
                ))
            })?;
            identity_mem = Some(Arc::new(DmaPortGuestMem::from_mem_bus(bus, ctx.world)));
            Arc::new(DmaPortGuestMem::new(
                lookup,
                format!("{}.dma", self.id),
                ctx.world,
            ))
        } else {
            let bus = ctx.mem_bus.clone().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "virtio-pci slot unit '{}' requires a memory bus for DMA",
                    self.id
                ))
            })?;
            Arc::new(DmaPortGuestMem::from_mem_bus(bus, ctx.world))
        };
        let backend: Box<dyn VirtioBackend> = if let Some(identity) = identity_mem {
            Box::new(AccessPlatformBackend::with_identity(backend, identity))
        } else {
            backend
        };
        let msi = Arc::new(DeferredMsiSender {
            cell: Arc::clone(&self.slot_msi),
        });
        let mut device = VirtioPci::new(bdf, backend, mem, msi);
        if let Some(line) = binding.intx.and_then(|line| u8::try_from(line).ok()) {
            device.set_interrupt_line(line);
        }
        *self.slot_device.lock_or_recover() = Some(Arc::new(Mutex::new(device)));
        Ok(())
    }
}

impl Unit for VirtioPciUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn quiesce(&mut self) -> QuiesceStatus {
        QuiesceStatus::Ready
    }

    fn set_power(&mut self, state: UnitPowerState) -> RhetResult<()> {
        if matches!(state, UnitPowerState::On | UnitPowerState::Off) {
            if let Some(device) = self.slot_device.lock_or_recover().as_ref() {
                device.lock_or_recover().reset_slot();
            }
        }
        Ok(())
    }

    fn shutdown(&mut self) -> RhetResult<()> {
        if let Some(device) = self.slot_device.lock_or_recover().as_ref() {
            device.lock_or_recover().reset_slot();
        }
        Ok(())
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        let slot_binding = { *self.slot_binding.lock_or_recover() };
        if let Some(binding) = slot_binding {
            return self.realize_slot(ctx, binding);
        }
        let (virtio_host, pci_host) = {
            let host_unit = ctx
                .registry
                .get(&UnitId::new(self.host_id.clone()))
                .ok_or_else(|| {
                    RhetError::UnitNotFound(format!(
                        "virtio-pci host unit '{}' for '{}'",
                        self.host_id, self.id
                    ))
                })?;
            let guard = host_unit.lock_or_recover();
            (
                guard.shared::<crate::VirtioPciHostHandle>(),
                guard.shared::<Mutex<PciHost>>(),
            )
        };
        if let Some(virtio_host) = virtio_host {
            virtio_host.0.prepare_host_io();
            let kicker = virtio_host.0.rx_kicker();
            let backend = self.take_backend(kicker)?;
            let line = ctx.irq_router.get_line(self.id(), "irq")?;
            let dma_port = if self.iommu.is_some() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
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
        if let Some(pci_host) = pci_host {
            let backend = self.take_backend(Arc::new(crate::NullKicker))?;
            let line = ctx.irq_router.get_line(self.id(), "irq")?;
            let route = match self.irq_domain.as_deref() {
                Some(domain) => {
                    let stream = self.stream_id.unwrap_or(0);
                    Some(ctx.irq_domain_msi_sender(domain, stream).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "virtio-pci unit '{}': IrqDomain boundary '{}' is not realized",
                            self.id, domain
                        ))
                    })?)
                }
                None => None,
            };
            // Generic hosts route MSI-X through the manifest IrqDomain when
            // configured, else pulse the manifest-declared endpoint IRQ line.
            let msi = rhetsim_virtio_api::host::generic_pci_msi_sender(&line, route);
            let mut identity_mem: Option<Arc<dyn GuestMem>> = None;
            let mut dma_port = None;
            let mem: Arc<dyn GuestMem> = if let Some(iommu_id) = self.iommu.as_deref() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}': iommu '{}' requires a boundary DmaPort",
                        self.id, iommu_id
                    ))
                })?;
                let bus = ctx.mem_bus.clone().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}' requires a memory bus for DMA",
                        self.id
                    ))
                })?;
                identity_mem = Some(Arc::new(DmaPortGuestMem::from_mem_bus(bus, ctx.world)));
                let port = DmaPortGuestMem::new(lookup, format!("{}.dma", self.id), ctx.world);
                dma_port = Some(port.clone());
                Arc::new(port)
            } else {
                let bus = ctx.mem_bus.clone().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}' requires a memory bus for DMA",
                        self.id
                    ))
                })?;
                Arc::new(DmaPortGuestMem::from_mem_bus(bus, ctx.world))
            };
            let backend: Box<dyn VirtioBackend> = if let Some(identity) = identity_mem {
                Box::new(AccessPlatformBackend::with_identity(backend, identity))
            } else {
                backend
            };
            let mut host = pci_host.lock_or_recover();
            let bdf = host.next_bdf().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "no free PCIe root port for virtio-pci unit '{}'",
                    self.id
                ))
            })?;
            if let Some(iommu_id) = self.iommu.as_deref() {
                let start_bus = host.iommu_range_start_bus(iommu_id).ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}': unknown virtio-iommu unit '{iommu_id}'; declare the iommu before dependent devices",
                        self.id
                    ))
                })?;
                if bdf.0 < start_bus {
                    return Err(RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}': bus {} is outside the VIOT range of virtio-iommu '{iommu_id}' (starting at bus {start_bus})",
                        self.id, bdf.0
                    )));
                }
                let port = dma_port.as_ref().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}': iommu '{iommu_id}' requires a boundary DmaPort",
                        self.id
                    ))
                })?;
                port.set_stream(rhetsim_virtio_api::viot_endpoint(bdf, start_bus))
                    .map_err(|fault| {
                        RhetError::InvalidConfig(format!(
                            "virtio-pci unit '{}': DMA port stream binding failed: {fault}",
                            self.id
                        ))
                    })?;
            }
            let mut device = VirtioPci::new(bdf, backend, mem, msi);
            device.set_intx_line(line);
            host.add_device(Box::new(device))?;
            return Ok(());
        }
        Err(RhetError::InvalidConfig(format!(
            "virtio-pci host unit '{}' is neither a VirtioPciHost nor a PCI host bridge",
            self.host_id
        )))
    }
}

impl SlotEndpoint for VirtioPciUnit {
    fn prepare_slot(&mut self, binding: &SlotBinding) -> RhetResult<()> {
        *self.slot_binding.lock_or_recover() = Some(*binding);
        Ok(())
    }

    fn attach(&mut self, host: &mut dyn std::any::Any, binding: &SlotBinding) -> RhetResult<()> {
        if *self.slot_attached.lock_or_recover() {
            return Ok(());
        }
        let bdf = binding.bdf.ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio-pci slot unit '{}' requires a fixed endpoint BDF",
                self.id
            ))
        })?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        let device = self.slot_device.lock_or_recover().clone().ok_or_else(|| {
            RhetError::InvalidState(format!(
                "virtio-pci slot unit '{}' was not realized",
                self.id
            ))
        })?;
        if let Some(line) = binding.intx.and_then(|line| u8::try_from(line).ok()) {
            device.lock_or_recover().set_interrupt_line(line);
        }
        pci.bind_slot_function(
            bdf,
            Box::new(SharedVirtioPci {
                bdf,
                device: Arc::clone(&device),
            }),
        )?;
        *self.slot_attached.lock_or_recover() = true;
        *self.slot_msi.lock_or_recover() = pci.endpoint_msi_sender_for(binding.intx);
        pci.set_slot_presence(bdf, true)?;
        if pci.slot_state(bdf).is_some_and(|slot| slot.power_on) {
            pci.set_slot_power(bdf, false)?;
        }
        Ok(())
    }

    fn detach(&mut self, host: &mut dyn std::any::Any, binding: &SlotBinding) -> RhetResult<()> {
        if !*self.slot_attached.lock_or_recover() {
            return Ok(());
        }
        let bdf = binding.bdf.ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio-pci slot unit '{}' requires a fixed endpoint BDF",
                self.id
            ))
        })?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        // Deassert any asserted INTx while the slot MSI sender is still
        // installed; dropping `slot_msi` first would turn the deferred clear
        // into a silent no-op and leave the line permanently high.
        if let Some(device) = self.slot_device.lock_or_recover().clone() {
            device.lock_or_recover().clear_intx();
        }
        let detach = pci.detach_slot_function(bdf);
        let presence = pci.set_slot_presence(bdf, false);
        if detach.is_ok() && presence.is_ok() {
            *self.slot_msi.lock_or_recover() = None;
            *self.slot_attached.lock_or_recover() = false;
            *self.slot_device.lock_or_recover() = None;
        }
        detach?;
        presence?;
        Ok(())
    }

    fn set_power(
        &mut self,
        host: &mut dyn std::any::Any,
        binding: &SlotBinding,
        on: bool,
    ) -> RhetResult<()> {
        let bdf = binding.bdf.ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio-pci slot unit '{}' requires a fixed endpoint BDF",
                self.id
            ))
        })?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        pci.set_slot_power(bdf, on)
    }

    fn set_attention(
        &mut self,
        host: &mut dyn std::any::Any,
        binding: &SlotBinding,
        asserted: bool,
    ) -> RhetResult<()> {
        let bdf = binding.bdf.ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio-pci slot unit '{}' requires a fixed endpoint BDF",
                self.id
            ))
        })?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        pci.set_slot_attention(bdf, asserted)
    }
}

unit_capabilities! {
    VirtioPciUnit {
        slot_endpoint: |this| {
            Some(this)
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::bus::irq_bus::IrqRouter;
    use rhetsim_kit::error::RhetResult;
    use rhetsim_kit::rhetsim_core::bus::mem_bus::MemBus;
    use rhetsim_kit::rhetsim_core::irq::IrqSink;
    use rhetsim_kit::rhetsim_core::registry::UnitRegistry;
    use rhetsim_kit::security::SecurityWorld;
    use rhetsim_kit::sync::MutexExt;
    use rhetsim_kit::unit::{RealizeCtx, SlotBinding, SlotEndpoint, Unit};
    use std::sync::Arc;

    struct DetachTestBackend;

    impl VirtioBackend for DetachTestBackend {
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
        ) -> RhetResult<Option<u32>> {
            Ok(Some(0))
        }
        fn reset(&mut self) {}
    }

    #[derive(Default)]
    struct SinkLog {
        events: Mutex<Vec<(u32, bool)>>,
    }

    impl IrqSink for SinkLog {
        fn raise(&self, irq_num: u32) -> RhetResult<()> {
            self.events.lock_or_recover().push((irq_num, true));
            Ok(())
        }

        fn lower(&self, irq_num: u32) -> RhetResult<()> {
            self.events.lock_or_recover().push((irq_num, false));
            Ok(())
        }

        fn irq_count(&self) -> u32 {
            64
        }
    }

    #[test]
    fn slot_detach_clears_asserted_intx_before_dropping_sender() {
        let mut host = PciHost::with_ecam_base(0x3000_0000);
        let sink = Arc::new(SinkLog::default());
        host.set_endpoint_irq_sink(Arc::clone(&sink) as Arc<dyn IrqSink>);
        let bdf = (1, 0, 0);
        host.declare_slot(bdf, Some((0x4000_0000, 0x4000)), true)
            .expect("declare slot");
        let binding = SlotBinding {
            bdf: Some(bdf),
            intx: Some(32),
            window: Some((0x4000_0000, 0x4000)),
            guest_requests: true,
        };
        let mem_bus = Arc::new(MemBus::new("test-mem"));
        let registry = UnitRegistry::new();
        let mut router = IrqRouter::new();
        let mut ctx = RealizeCtx {
            mem_bus: Some(mem_bus),
            hart_id: None,
            dma_ports: None,
            translation_domains: None,
            irq_domains: None,
            irq_router: &mut router,
            registry: &registry,
            shared_providers: &[],
            shared_timers: &[],
            world: SecurityWorld::Normal,
        };
        let mut unit = VirtioPciUnit::new(
            "dev0",
            "rhetsim-io-virtio-blk-pci",
            "ignored-in-slot-mode",
            Box::new(DetachTestBackend),
        );
        unit.prepare_slot(&binding).expect("prepare slot");
        unit.realize(&mut ctx).expect("slot realize");
        unit.attach(&mut host, &binding).expect("slot attach");

        let device = unit
            .slot_device
            .lock_or_recover()
            .clone()
            .expect("slot device");
        device.lock_or_recover().signal_vector(VIRTIO_MSI_NO_VECTOR);
        assert_eq!(&*sink.events.lock_or_recover(), &[(32, true)]);

        unit.detach(&mut host, &binding).expect("slot detach");
        assert_eq!(
            &*sink.events.lock_or_recover(),
            &[(32, true), (32, false)],
            "detach must deassert INTx before the deferred sender is dropped"
        );
        assert!(unit.slot_msi.lock_or_recover().is_none());
        assert!(unit.slot_device.lock_or_recover().is_none());
    }
}
