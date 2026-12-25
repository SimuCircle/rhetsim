//! Modern virtio-mmio transport (version 2).
//!
//! A small MMIO window exposes the standard register layout; queues use the
//! split-ring layout and the device reads and writes descriptor rings through
//! [`GuestMem`]. Completions assert a level-triggered interrupt line until the
//! guest acknowledges them through `InterruptACK`.

use crate::virtqueue;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{GuestMem, MemAccessSize, MemTarget};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::sync::{MutexExt, RwLockExt};
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_virtio_api::VirtioBackend;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

const MAGIC: u32 = 0x7472_6976; // "virt"
const VERSION: u32 = 2;
const VENDOR_ID: u32 = 0;
const CONFIG_SPACE: u64 = 0x100;
const DEFAULT_QUEUE_SIZE: u16 = 128;

struct Queue {
    num_max: u16,
    size: u16,
    desc: u64,
    driver: u64,
    device: u64,
    ready: bool,
    last_avail: u16,
}

impl Queue {
    fn new(num_max: u16) -> Self {
        Self {
            num_max,
            size: num_max,
            desc: 0,
            driver: 0,
            device: 0,
            ready: false,
            last_avail: 0,
        }
    }

    fn reset(&mut self) {
        self.size = self.num_max;
        self.desc = 0;
        self.driver = 0;
        self.device = 0;
        self.ready = false;
        self.last_avail = 0;
    }
}

struct State {
    device_feature_select: u32,
    driver_feature_select: u32,
    driver_features: u64,
    status: u8,
    queue_select: u16,
    queues: Vec<Queue>,
    interrupt_status: u32,
    config_generation: u32,
}

pub struct VirtioMmio {
    base: u64,
    size: u64,
    mem: Arc<dyn GuestMem>,
    irq: IrqLine,
    target_id: AtomicU32,
    backend: Mutex<Box<dyn VirtioBackend>>,
    notify_lock: Mutex<()>,
    state: Mutex<State>,
}

impl VirtioMmio {
    pub fn new(
        base: u64,
        size: u64,
        backend: Box<dyn VirtioBackend>,
        mem: Arc<dyn GuestMem>,
        irq: IrqLine,
    ) -> Self {
        let queues = (0..backend.num_queues())
            .map(|_| Queue::new(DEFAULT_QUEUE_SIZE))
            .collect();
        Self {
            base,
            size,
            mem,
            irq,
            target_id: AtomicU32::new(0),
            backend: Mutex::new(backend),
            notify_lock: Mutex::new(()),
            state: Mutex::new(State {
                device_feature_select: 0,
                driver_feature_select: 0,
                driver_features: 0,
                status: 0,
                queue_select: 0,
                queues,
                interrupt_status: 0,
                config_generation: 0,
            }),
        }
    }

    fn debug_enabled() -> bool {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("RHETSIM_VIRTIO_DEBUG").is_some())
    }

    fn queue(state: &State) -> Option<&Queue> {
        state.queues.get(state.queue_select as usize)
    }

    fn read_word(&self, state: &State, offset: u64) -> u32 {
        if Self::debug_enabled() && offset < CONFIG_SPACE {
            eprintln!("virtio-mmio: rd {offset:#05x}");
        }
        let queue = Self::queue(state);
        match offset {
            0x000 => MAGIC,
            0x004 => VERSION,
            0x008 => u32::from(self.backend.lock_or_recover().device_type()),
            0x00c => VENDOR_ID,
            0x010 => {
                let features = self.backend.lock_or_recover().features();
                match state.device_feature_select {
                    0 => features as u32,
                    1 => (features >> 32) as u32,
                    _ => 0,
                }
            }
            0x014 => state.device_feature_select,
            0x020 => match state.driver_feature_select {
                0 => state.driver_features as u32,
                1 => (state.driver_features >> 32) as u32,
                _ => 0,
            },
            0x024 => state.driver_feature_select,
            0x028 => 0x1000, // legacy GuestPageSize; unused by version 2
            0x030 => u32::from(state.queue_select),
            0x034 => queue.map_or(0, |queue| u32::from(queue.num_max)),
            0x038 => queue.map_or(0, |queue| u32::from(queue.size)),
            0x03c => 0, // legacy QueueAlign
            0x040 => 0, // legacy QueuePFN
            0x044 => queue.map_or(0, |queue| u32::from(queue.ready)),
            0x050 => 0, // QueueNotify is write-only
            0x060 => state.interrupt_status,
            0x064 => 0, // InterruptACK is write-only
            0x070 => u32::from(state.status),
            0x080 => queue.map_or(0, |queue| queue.desc as u32),
            0x084 => queue.map_or(0, |queue| (queue.desc >> 32) as u32),
            0x090 => queue.map_or(0, |queue| queue.driver as u32),
            0x094 => queue.map_or(0, |queue| (queue.driver >> 32) as u32),
            0x0a0 => queue.map_or(0, |queue| queue.device as u32),
            0x0a4 => queue.map_or(0, |queue| (queue.device >> 32) as u32),
            0x0fc => state.config_generation,
            offset if offset >= CONFIG_SPACE => {
                let base = offset - CONFIG_SPACE;
                let mut word = 0u32;
                let backend = self.backend.lock_or_recover();
                for index in 0..4 {
                    word |= u32::from(backend.config_read(base + index)) << (index * 8);
                }
                if Self::debug_enabled() {
                    eprintln!("virtio-mmio: config read +{base:#x} -> {word:#010x}");
                }
                word
            }
            _ => 0,
        }
    }

    fn write_mmio(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        if offset >= CONFIG_SPACE {
            // Device configuration is read-only for the block device.
            return Ok(());
        }
        match size {
            MemAccessSize::U8 | MemAccessSize::U16 => {
                let width = size as u32;
                let aligned = offset & !3;
                let shift = (offset & 3) * 8;
                let mask = if width == 1 { 0xffu64 } else { 0xffffu64 };
                let current = {
                    let state = self.state.lock_or_recover();
                    u64::from(self.read_word(&state, aligned))
                };
                let merged = (current & !(mask << shift)) | ((val & mask) << shift);
                self.write_word(aligned, merged as u32);
            }
            MemAccessSize::U32 => self.write_word(offset & !3, val as u32),
            MemAccessSize::U64 => {
                self.write_word(offset, val as u32);
                self.write_word(offset + 4, (val >> 32) as u32);
            }
            MemAccessSize::U128 => {
                return Err(RhetError::InvalidConfig(
                    "virtio-mmio does not support 128-bit MMIO accesses".into(),
                ))
            }
        }
        Ok(())
    }

    fn write_word(&self, offset: u64, value: u32) {
        if Self::debug_enabled() {
            eprintln!("virtio-mmio: wr {offset:#05x} <- {value:#x}");
        }
        match offset {
            0x050 => {
                self.notify_queue(value as u16);
                return;
            }
            0x070 => {
                self.write_status(value as u8);
                return;
            }
            _ => {}
        }
        let mut state = self.state.lock_or_recover();
        match offset {
            0x014 => state.device_feature_select = value,
            0x020 => {
                let shift = match state.driver_feature_select {
                    0 => 0,
                    1 => 32,
                    _ => return,
                };
                let mask = 0xffff_ffffu64 << shift;
                state.driver_features =
                    (state.driver_features & !mask) | (u64::from(value) << shift);
            }
            0x024 => state.driver_feature_select = value,
            0x030 => state.queue_select = value as u16,
            0x038 => {
                let index = state.queue_select as usize;
                if let Some(queue) = state.queues.get_mut(index) {
                    if !queue.ready {
                        let requested = value as u16;
                        if virtqueue::valid_queue_size(requested) && requested <= queue.num_max {
                            queue.size = requested;
                        }
                    }
                }
            }
            0x044 => {
                let index = state.queue_select as usize;
                if let Some(queue) = state.queues.get_mut(index) {
                    queue.ready = value != 0
                        && virtqueue::valid_queue_size(queue.size)
                        && queue.size <= queue.num_max;
                }
            }
            0x064 => {
                state.interrupt_status &= !value;
                if state.interrupt_status == 0 {
                    let _ = self.irq.lower();
                }
            }
            0x080 => Self::queue_address(&mut state, |queue| &mut queue.desc, false, value),
            0x084 => Self::queue_address(&mut state, |queue| &mut queue.desc, true, value),
            0x090 => Self::queue_address(&mut state, |queue| &mut queue.driver, false, value),
            0x094 => Self::queue_address(&mut state, |queue| &mut queue.driver, true, value),
            0x0a0 => Self::queue_address(&mut state, |queue| &mut queue.device, false, value),
            0x0a4 => Self::queue_address(&mut state, |queue| &mut queue.device, true, value),
            _ => {}
        }
    }

    fn queue_address(
        state: &mut State,
        field: impl Fn(&mut Queue) -> &mut u64,
        high: bool,
        value: u32,
    ) {
        if let Some(queue) = state.queues.get_mut(state.queue_select as usize) {
            let slot = field(queue);
            if high {
                *slot = (*slot & u64::from(u32::MAX)) | (u64::from(value) << 32);
            } else {
                *slot = (*slot & !u64::from(u32::MAX)) | u64::from(value);
            }
        }
    }

    fn notify_queue(&self, queue: u16) {
        let _notify = self.notify_lock.lock_or_recover();
        self.notify_locked(queue);
        // A device may have produced a packet for another queue as a side
        // effect (virtio-net loopback does this on TX); poll the others too.
        let count = self.state.lock_or_recover().queues.len() as u16;
        for other in 0..count {
            if other != queue {
                self.notify_locked(other);
            }
        }
    }

    /// Notify one queue without holding the transport state lock across backend
    /// callbacks; callers must hold `notify_lock` for serialization.
    fn notify_locked(&self, index: u16) {
        let (size, desc, avail, used, last) = {
            let state = self.state.lock_or_recover();
            if state.status
                & (rhetsim_virtio_api::VIRTIO_STATUS_FEATURES_OK
                    | rhetsim_virtio_api::VIRTIO_STATUS_DRIVER_OK)
                != (rhetsim_virtio_api::VIRTIO_STATUS_FEATURES_OK
                    | rhetsim_virtio_api::VIRTIO_STATUS_DRIVER_OK)
            {
                return;
            }
            match state.queues.get(index as usize) {
                Some(queue) if queue.ready && queue.size != 0 => (
                    queue.size,
                    queue.desc,
                    queue.driver,
                    queue.device,
                    queue.last_avail,
                ),
                _ => return,
            }
        };
        let (last, processed) = {
            let mut backend = self.backend.lock_or_recover();
            if !backend.handles_queue(index) {
                return;
            }
            virtqueue::process_available(
                backend.as_mut(),
                self.mem.as_ref(),
                virtqueue::VirtQueueRings {
                    queue_index: index,
                    size,
                    desc,
                    avail,
                    used,
                },
                last,
            )
        };
        let interrupt = {
            let mut state = self.state.lock_or_recover();
            if let Some(queue) = state.queues.get_mut(index as usize) {
                queue.last_avail = last;
            }
            if processed {
                state.interrupt_status |= 1;
            }
            processed
        };
        if interrupt {
            let _ = self.irq.raise();
        }
        if Self::debug_enabled() {
            eprintln!("virtio-mmio: notify queue {index} processed={processed}");
        }
    }

    fn write_status(&self, requested: u8) {
        let _notify = self.notify_lock.lock_or_recover();
        if Self::debug_enabled() {
            eprintln!("virtio-mmio: status write {requested:#x}");
        }
        if requested == 0 {
            {
                let mut state = self.state.lock_or_recover();
                Self::reset_state_fields(&mut state);
            }
            self.backend.lock_or_recover().reset();
            let _ = self.irq.lower();
            return;
        }
        let driver_features = self.state.lock_or_recover().driver_features;
        let status = {
            let mut backend = self.backend.lock_or_recover();
            rhetsim_virtio_api::apply_status_write(backend.as_mut(), driver_features, requested)
        };
        self.state.lock_or_recover().status = status;
    }

    fn reset_state_fields(state: &mut State) {
        for queue in &mut state.queues {
            queue.reset();
        }
        state.status = 0;
        state.interrupt_status = 0;
        state.driver_features = 0;
        state.driver_feature_select = 0;
        state.device_feature_select = 0;
        state.queue_select = 0;
    }

    fn reset_device(&self) {
        let _notify = self.notify_lock.lock_or_recover();
        {
            let mut state = self.state.lock_or_recover();
            Self::reset_state_fields(&mut state);
        }
        self.backend.lock_or_recover().reset();
        let _ = self.irq.lower();
    }

    /// Poll the device's host-side RX queue (virtio-net).
    ///
    /// Host frames are delivered when the run loop polls; the MMIO transport
    /// has no vCPU kicker, so a no-op [`crate::RxKicker`] is sufficient.
    pub fn poll_rx(&self) {
        let _notify = self.notify_lock.lock_or_recover();
        let index = {
            let backend = self.backend.lock_or_recover();
            let Some(index) = backend.rx_queue() else {
                return;
            };
            if !backend.handles_queue(index) {
                return;
            }
            index
        };
        self.notify_locked(index);
    }
}

impl VirtioMmio {
    /// Reset queues, status, interrupt state and backend state.
    pub fn reset_state(&self) {
        self.reset_device();
    }
}

/// Catalog-built modern virtio-mmio transport unit.
///
/// The backend is supplied by the device class; the transport binds guest
/// memory and its interrupt line from the domain's `MemBus` and `IrqRouter`
/// during `Unit::realize`.
pub struct VirtioMmioUnit {
    id: UnitId,
    kind: &'static str,
    base: u64,
    size: u64,
    backend: Mutex<Option<Box<dyn VirtioBackend>>>,
    mmio: RwLock<Option<Arc<VirtioMmio>>>,
}

impl VirtioMmioUnit {
    /// Create a deferring MMIO transport over `backend`.
    pub fn new(
        id: &str,
        kind: &'static str,
        base: u64,
        size: u64,
        backend: Box<dyn VirtioBackend>,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            kind,
            base,
            size,
            backend: Mutex::new(Some(backend)),
            mmio: RwLock::new(None),
        }
    }
}

impl Unit for VirtioMmioUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if self.mmio.read_or_recover().is_some() {
            return Ok(());
        }
        let backend = self
            .backend
            .lock_or_recover()
            .take()
            .ok_or_else(|| RhetError::InvalidState("virtio backend already consumed".into()))?;
        let bus = ctx.mem_bus.clone().ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio unit '{}' requires a memory bus for DMA",
                self.id
            ))
        })?;
        let line = ctx.irq_router.get_line(self.id(), "irq")?;
        let mmio = VirtioMmio::new(
            self.base,
            self.size,
            backend,
            Arc::new(
                rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::from_mem_bus(bus, ctx.world),
            ),
            line,
        );
        *self.mmio.write_or_recover() = Some(Arc::new(mmio));
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        if let Some(mmio) = self.mmio.read_or_recover().clone() {
            mmio.reset_state();
        }
        Ok(())
    }
}

impl rhetsim_kit::unit::HostPoll for VirtioMmioUnit {
    fn poll_host(&self) {
        if let Some(mmio) = self.mmio.read_or_recover().clone() {
            mmio.poll_rx();
        }
    }

    fn needs_host_poll(&self) -> bool {
        true
    }
}

unit_capabilities! {
    VirtioMmioUnit {
        mem_target: |this| {
            Some(this)
        },
        irq_source_descs: |_this| Some({
            static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
        host_poll: |this| {
            Some(this)
        },
    }
}

impl MemTarget for VirtioMmioUnit {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let mmio =
            self.mmio.read_or_recover().clone().ok_or_else(|| {
                RhetError::InvalidState("virtio-mmio unit is not realized".into())
            })?;
        mmio.read(offset, size)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        let mmio =
            self.mmio.read_or_recover().clone().ok_or_else(|| {
                RhetError::InvalidState("virtio-mmio unit is not realized".into())
            })?;
        mmio.write(offset, size, val)
    }
}

impl MemTarget for VirtioMmio {
    fn target_id(&self) -> u32 {
        self.target_id.load(Ordering::Relaxed)
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let state = self.state.lock_or_recover();
        let value = match size {
            MemAccessSize::U8 => {
                let aligned = offset & !3;
                let shift = (offset & 3) * 8;
                u64::from((self.read_word(&state, aligned) >> shift) & 0xff)
            }
            MemAccessSize::U16 => {
                let aligned = offset & !3;
                let shift = (offset & 3) * 8;
                u64::from((self.read_word(&state, aligned) >> shift) & 0xffff)
            }
            MemAccessSize::U32 => u64::from(self.read_word(&state, offset & !3)),
            MemAccessSize::U64 => {
                let high_offset = offset.checked_add(4).ok_or_else(|| {
                    RhetError::InvalidConfig(
                        "virtio-mmio 64-bit access overflows the address space".into(),
                    )
                })?;
                let low = u64::from(self.read_word(&state, offset));
                let high = u64::from(self.read_word(&state, high_offset));
                low | (high << 32)
            }
            MemAccessSize::U128 => {
                return Err(RhetError::InvalidConfig(
                    "virtio-mmio does not support 128-bit MMIO accesses".into(),
                ))
            }
        };
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        self.write_mmio(offset, size, val)
    }
}
