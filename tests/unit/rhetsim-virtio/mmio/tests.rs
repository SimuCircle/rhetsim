use rhetsim_kit::bus::irq_bus::IrqRouter;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::MemAttrs;
use rhetsim_kit::mem::MemTarget;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::rhetsim_core::mem_handle::UnitMemTarget;
use rhetsim_kit::rhetsim_core::registry::UnitRegistry;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitId};
use rhetsim_mem_dram::Dram;
use rhetsim_virtio::mmio::*;
use rhetsim_virtio::pci::VirtioDesc;
use rhetsim_virtio::pci::VIRTIO_F_VERSION_1;
use rhetsim_virtio_api::VirtioBackend;
use rhetsim_virtio_api::VIRTIO_MMIO_SIZE;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

struct TestMem {
    data: Mutex<Vec<u8>>,
}

impl TestMem {
    fn new(size: usize) -> Self {
        Self {
            data: Mutex::new(vec![0u8; size]),
        }
    }
}

impl GuestMem for TestMem {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let data = self.data.lock().unwrap();
        let start = usize::try_from(addr)
            .ok()
            .filter(|start| start.checked_add(len).is_some_and(|end| end <= data.len()))
            .ok_or(RhetError::AddressNotMapped(addr))?;
        Ok(data[start..start + len].to_vec())
    }

    fn write_guest(&self, addr: u64, bytes: &[u8]) -> RhetResult<()> {
        let mut data = self.data.lock().unwrap();
        let start = usize::try_from(addr)
            .ok()
            .filter(|start| {
                start
                    .checked_add(bytes.len())
                    .is_some_and(|end| end <= data.len())
            })
            .ok_or(RhetError::AddressNotMapped(addr))?;
        data[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

struct RecordingBackend {
    calls: Arc<AtomicUsize>,
    sectors: u64,
    features: u64,
}

impl VirtioBackend for RecordingBackend {
    fn device_type(&self) -> u16 {
        2
    }
    fn class_code(&self) -> u32 {
        0
    }
    fn features(&self) -> u64 {
        self.features
    }
    fn num_queues(&self) -> u16 {
        1
    }
    fn config_read(&self, offset: u64) -> u8 {
        if offset < 8 {
            (self.sectors >> (offset * 8)) as u8
        } else {
            0
        }
    }
    fn handle(
        &mut self,
        _queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(status) = chain.iter().find(|desc| desc.flags & 2 != 0) {
            mem.write_guest(status.addr, &[0u8])?;
        }
        Ok(Some(1))
    }
    fn reset(&mut self) {}
}

#[derive(Default)]
struct RecordingSink {
    lines: Mutex<Vec<(u32, bool)>>,
}

impl IrqSink for RecordingSink {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.lines.lock().unwrap().push((irq_num, true));
        Ok(())
    }
    fn lower(&self, irq_num: u32) -> RhetResult<()> {
        self.lines.lock().unwrap().push((irq_num, false));
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        32
    }
}

fn make_device(mem: Arc<TestMem>, sink: Arc<RecordingSink>) -> (VirtioMmio, Arc<AtomicUsize>) {
    make_device_with_features(mem, sink, rhetsim_virtio::pci::VIRTIO_F_VERSION_1)
}

fn make_device_with_features(
    mem: Arc<TestMem>,
    sink: Arc<RecordingSink>,
    features: u64,
) -> (VirtioMmio, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let backend = RecordingBackend {
        calls: calls.clone(),
        sectors: 0x1234_5678_9abc_def0,
        features,
    };
    let guest_mem: Arc<dyn GuestMem> = mem;
    let irq = IrqLine::new(sink, 1);
    (
        VirtioMmio::new(
            0x1000_1000,
            VIRTIO_MMIO_SIZE,
            Box::new(backend),
            guest_mem,
            irq,
        ),
        calls,
    )
}

fn read32(dev: &VirtioMmio, offset: u64) -> u32 {
    dev.read(offset, MemAccessSize::U32).unwrap() as u32
}

fn write32(dev: &VirtioMmio, offset: u64, value: u32) {
    dev.write(offset, MemAccessSize::U32, u64::from(value))
        .unwrap();
}

#[test]
fn identifies_device_and_config() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, _calls) = make_device(mem, sink);

    assert_eq!(read32(&dev, 0x000), 0x7472_6976);
    assert_eq!(read32(&dev, 0x004), 2);
    assert_eq!(read32(&dev, 0x008), 2);
    assert_eq!(read32(&dev, 0x00c), 0);
    write32(&dev, 0x014, 0);
    assert_eq!(read32(&dev, 0x010), 0);
    write32(&dev, 0x014, 1);
    assert_eq!(read32(&dev, 0x010), 1); // VIRTIO_F_VERSION_1

    let capacity = dev.read(0x100, MemAccessSize::U64).unwrap();
    assert_eq!(capacity, 0x1234_5678_9abc_def0);
}

#[test]
fn queue_notify_completes_request_and_asserts_irq() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, calls) = make_device(mem.clone(), sink.clone());

    // Descriptor 0: device-readable request; descriptor 1: writable status.
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x400u64.to_le_bytes());
    desc.extend_from_slice(&16u32.to_le_bytes());
    desc.extend_from_slice(&1u16.to_le_bytes()); // VIRTQ_DESC_F_NEXT
    desc.extend_from_slice(&1u16.to_le_bytes()); // next = 1
    mem.write_guest(0x100, &desc).unwrap();
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x500u64.to_le_bytes());
    desc.extend_from_slice(&1u32.to_le_bytes());
    desc.extend_from_slice(&2u16.to_le_bytes()); // VIRTQ_DESC_F_WRITE
    desc.extend_from_slice(&0u16.to_le_bytes());
    mem.write_guest(0x110, &desc).unwrap();

    mem.write_guest(0x200, &[0u8; 2]).unwrap(); // avail flags
    mem.write_guest(0x202, &1u16.to_le_bytes()).unwrap(); // avail idx
    mem.write_guest(0x204, &0u16.to_le_bytes()).unwrap(); // ring[0] = head 0

    write32(&dev, 0x070, 1 | 2); // ACKNOWLEDGE | DRIVER
    write32(&dev, 0x030, 0); // queue select
    write32(&dev, 0x038, 8); // queue size
    write32(&dev, 0x080, 0x100); // desc
    write32(&dev, 0x090, 0x200); // driver (avail)
    write32(&dev, 0x0a0, 0x300); // device (used)
    write32(&dev, 0x044, 1); // ready
    write32(&dev, 0x024, 1); // driver_feature_select = high word
    write32(&dev, 0x020, 1); // VIRTIO_F_VERSION_1
    write32(&dev, 0x070, 1 | 2 | 4 | 8); // FEATURES_OK | DRIVER_OK
    assert_eq!(read32(&dev, 0x070), 1 | 2 | 4 | 8);

    write32(&dev, 0x050, 0); // notify queue 0

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let used = mem.read_guest(0x300, 6).unwrap();
    assert_eq!(u16::from_le_bytes([used[2], used[3]]), 1); // used idx
    assert_eq!(u16::from_le_bytes([used[4], used[5]]), 0); // head id
    assert_eq!(mem.read_guest(0x500, 1).unwrap(), vec![0u8]);
    assert_eq!(read32(&dev, 0x060), 1); // interrupt status
    assert_eq!(&*sink.lines.lock().unwrap(), &[(1, true)]);

    write32(&dev, 0x064, 1); // ACK
    assert_eq!(read32(&dev, 0x060), 0);
    assert_eq!(&*sink.lines.lock().unwrap(), &[(1, true), (1, false)]);
}

#[test]
fn status_reset_clears_queue_and_irq() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, _calls) = make_device(mem, sink.clone());

    write32(&dev, 0x030, 0);
    write32(&dev, 0x044, 1);
    assert_eq!(read32(&dev, 0x044), 1);
    write32(&dev, 0x070, 0); // reset
    assert_eq!(read32(&dev, 0x044), 0);
    assert_eq!(read32(&dev, 0x060), 0);
    assert_eq!(&*sink.lines.lock().unwrap(), &[(1, false)]);
}

#[test]
fn feature_negotiation_validates_version_one_and_subset() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, _calls) = make_device(mem, sink);

    // Valid VERSION_1 negotiation.
    write32(&dev, 0x024, 1);
    write32(&dev, 0x020, 1);
    write32(&dev, 0x070, 0x0f);
    assert_eq!(read32(&dev, 0x070), 0x0f);

    // EVENT_IDX is not offered: unsupported bit clears FEATURES_OK/DRIVER_OK.
    write32(&dev, 0x070, 0);
    write32(&dev, 0x024, 0);
    write32(&dev, 0x020, 1 << 29);
    write32(&dev, 0x024, 1);
    write32(&dev, 0x020, 1);
    write32(&dev, 0x070, 0x0f);
    assert_eq!(read32(&dev, 0x070), 0x03);

    // Missing VERSION_1 rejects FEATURES_OK.
    write32(&dev, 0x070, 0);
    write32(&dev, 0x024, 1);
    write32(&dev, 0x020, 0);
    write32(&dev, 0x070, 0x0f);
    assert_eq!(read32(&dev, 0x070), 0x03);

    // DRIVER_OK is not accepted without FEATURES_OK.
    write32(&dev, 0x070, 0);
    write32(&dev, 0x024, 1);
    write32(&dev, 0x020, 1);
    write32(&dev, 0x070, 1 | 2 | 4);
    assert_eq!(read32(&dev, 0x070), 0x03);
}

#[test]
fn event_idx_is_accepted_when_offered() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, _calls) = make_device_with_features(
        mem,
        sink,
        rhetsim_virtio::pci::VIRTIO_F_VERSION_1 | rhetsim_virtio::pci::VIRTIO_F_EVENT_IDX,
    );
    write32(&dev, 0x024, 0);
    write32(&dev, 0x020, 1 << 29);
    write32(&dev, 0x024, 1);
    write32(&dev, 0x020, 1);
    write32(&dev, 0x070, 0x0f);
    assert_eq!(read32(&dev, 0x070), 0x0f);
}

#[test]
fn queue_size_validation_rejects_invalid_values() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, _calls) = make_device(mem, sink);
    assert_eq!(read32(&dev, 0x034), 128, "queue maximum");
    write32(&dev, 0x030, 0); // queue select
    for invalid in [0u32, 3, 6, 256] {
        write32(&dev, 0x038, invalid);
        assert_eq!(read32(&dev, 0x038), 128, "invalid size {invalid} ignored");
    }
    write32(&dev, 0x038, 8);
    assert_eq!(read32(&dev, 0x038), 8);
    write32(&dev, 0x044, 1);
    assert_eq!(read32(&dev, 0x044), 1);
    write32(&dev, 0x038, 16);
    assert_eq!(read32(&dev, 0x038), 8, "size locked once ready");
}

#[test]
fn notify_before_driver_ok_is_ignored() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, calls) = make_device(mem.clone(), sink);
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x400u64.to_le_bytes());
    desc.extend_from_slice(&4u32.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    mem.write_guest(0x100, &desc).unwrap();
    mem.write_guest(0x202, &1u16.to_le_bytes()).unwrap();
    mem.write_guest(0x204, &0u16.to_le_bytes()).unwrap();

    write32(&dev, 0x030, 0);
    write32(&dev, 0x038, 4);
    write32(&dev, 0x080, 0x100);
    write32(&dev, 0x090, 0x200);
    write32(&dev, 0x0a0, 0x300);
    write32(&dev, 0x044, 1);
    write32(&dev, 0x050, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        u16::from_le_bytes(mem.read_guest(0x302, 2).unwrap().try_into().unwrap()),
        0
    );

    write32(&dev, 0x024, 1);
    write32(&dev, 0x020, 1);
    write32(&dev, 0x070, 0x0f);
    write32(&dev, 0x050, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        u16::from_le_bytes(mem.read_guest(0x302, 2).unwrap().try_into().unwrap()),
        1
    );
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn randomized_mmio_accesses_do_not_panic() {
    let mem = Arc::new(TestMem::new(0x1000));
    let sink = Arc::new(RecordingSink::default());
    let (dev, _calls) = make_device(mem, sink);
    let mut rng = Lcg(0x6d6d_696f_6675_7a7a);
    let offsets = [
        0u64,
        4,
        0x14,
        0x20,
        0x24,
        0x30,
        0x34,
        0x38,
        0x44,
        0x50,
        0x60,
        0x64,
        0x70,
        0x80,
        0x90,
        0xa0,
        0x100,
        VIRTIO_MMIO_SIZE - 4,
        VIRTIO_MMIO_SIZE,
        u64::MAX - 1,
    ];
    let sizes = [
        MemAccessSize::U8,
        MemAccessSize::U16,
        MemAccessSize::U32,
        MemAccessSize::U64,
    ];
    for _ in 0..512 {
        let offset = offsets[(rng.next() as usize) % offsets.len()];
        let size = sizes[(rng.next() as usize) % sizes.len()];
        if rng.next() & 1 == 0 {
            let _ = dev.read(offset, size);
        } else {
            let _ = dev.write(offset, size, rng.next());
        }
    }
}

struct SelfDmaBackend {
    calls: Arc<AtomicUsize>,
    self_base: u64,
}

impl VirtioBackend for SelfDmaBackend {
    fn device_type(&self) -> u16 {
        2
    }
    fn class_code(&self) -> u32 {
        0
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
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _ = mem.read_guest(self.self_base, 4)?;
        Ok(Some(0))
    }
    fn reset(&mut self) {}
}

#[test]
fn self_dma_to_mmio_window_fails_closed_without_deadlock() {
    const BASE: u64 = 0x1000_1000;
    let mut bus = MemBus::new("virtio-self-dma");
    bus.map(
        Arc::new(Dram::with_base("dram0", 0x10000, 0)) as Arc<dyn MemTarget>,
        0,
        MemAttrs::rw(),
        None,
    )
    .expect("map dram");
    let bus = Arc::new(bus);
    let unit_id = UnitId::new("virtio0");
    let sink = Arc::new(RecordingSink::default());
    let mut irq_router = IrqRouter::new();
    irq_router.register_line(&unit_id, "irq", IrqLine::new(sink, 1));
    let registry = UnitRegistry::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut unit = VirtioMmioUnit::new(
        "virtio0",
        "test-virtio",
        BASE,
        VIRTIO_MMIO_SIZE,
        Box::new(SelfDmaBackend {
            calls: Arc::clone(&calls),
            self_base: BASE,
        }),
    );
    let mut ctx = RealizeCtx {
        mem_bus: Some(Arc::clone(&bus)),
        hart_id: None,
        initiator_id: 0,
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        world: SecurityWorld::Normal,
        irq_router: &mut irq_router,
        registry: &registry,
        shared_providers: &[],
        shared_timers: &[],
    };
    unit.realize(&mut ctx).expect("realize virtio-mmio unit");
    let unit: Arc<Mutex<Box<dyn Unit>>> = Arc::new(Mutex::new(Box::new(unit)));
    bus.map_dynamic(
        Arc::new(UnitMemTarget::new(unit)),
        BASE,
        MemAttrs::rw().without_dma(),
        None,
    )
    .expect("map virtio mmio");

    let write_u32 = |offset: u64, value: u64| {
        bus.write(
            BASE + offset,
            MemAccessSize::U32,
            value,
            0,
            SecurityWorld::Root,
        )
        .expect("mmio write");
    };
    let write_bytes = |addr: u64, bytes: &[u8]| {
        for (index, byte) in bytes.iter().enumerate() {
            bus.write(
                addr + index as u64,
                MemAccessSize::U8,
                u64::from(*byte),
                0,
                SecurityWorld::Root,
            )
            .expect("ram write");
        }
    };
    // Descriptor 0: readable request; descriptor 1: writable status.
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x400u64.to_le_bytes());
    desc.extend_from_slice(&4u32.to_le_bytes());
    desc.extend_from_slice(&1u16.to_le_bytes());
    desc.extend_from_slice(&1u16.to_le_bytes());
    write_bytes(0x100, &desc);
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x500u64.to_le_bytes());
    desc.extend_from_slice(&1u32.to_le_bytes());
    desc.extend_from_slice(&2u16.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    write_bytes(0x110, &desc);
    write_bytes(0x200, &[0u8; 2]);
    write_bytes(0x202, &1u16.to_le_bytes());
    write_bytes(0x204, &0u16.to_le_bytes());

    write_u32(0x070, 1 | 2);
    write_u32(0x030, 0);
    write_u32(0x038, 8);
    write_u32(0x080, 0x100);
    write_u32(0x090, 0x200);
    write_u32(0x0a0, 0x300);
    write_u32(0x044, 1);
    write_u32(0x024, 1);
    write_u32(0x020, 1);
    write_u32(0x070, 1 | 2 | 4 | 8);
    write_u32(0x050, 0);

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let used_idx = bus
        .read(0x302, MemAccessSize::U16, 0, SecurityWorld::Root)
        .expect("used idx") as u16;
    assert_eq!(used_idx, 1);
    let status = bus
        .read(0x500, MemAccessSize::U8, 0, SecurityWorld::Root)
        .expect("status byte") as u8;
    assert_eq!(status, 1);
}
