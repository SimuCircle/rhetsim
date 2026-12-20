use rhetsim_kit::error::OmniError;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::prelude::Unit;
use rhetsim_kit::rhetsim_core::irq::MsiDesc;
use rhetsim_kit::rhetsim_core::irq::MsiSender;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::RealizeCtx;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::unit::UnitId;
use rhetsim_pci::PciFunction;
use rhetsim_pci::PciHost;
use rhetsim_virtio::pci::*;
use std::any::Any;
use std::sync::Arc;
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
fn msix_function_mask_holds_pending_and_unmask_replays() {
    let (mut dev, msi) = msix_device();
    write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 0);
    // Function mask (control bit 14) while MSI-X is enabled (bit 15).
    dev.config_write(0x42, 2, 0xC000);
    assert_eq!(dev.config_read(0x42, 2) & 0x03ff, 3, "table size preserved");
    dev.signal_vector(0);
    assert!(
        msi.sends.lock().unwrap().is_empty(),
        "function-masked: held"
    );
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 1, "vector 0 pending while function-masked");

    // Clearing the function mask replays the pending vector without INTx.
    dev.config_write(0x42, 2, 0x8000);
    assert_eq!(&*msi.sends.lock().unwrap(), &[(0, 0x30)]);
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 0);
}

#[test]
fn msix_table_writes_are_atomic_per_access() {
    let (mut dev, msi) = msix_device();
    write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 1);
    dev.signal_vector(0);
    assert!(msi.sends.lock().unwrap().is_empty());

    // A partial entry write while still masked must not replay with stale or
    // half-written fields.
    let new_addr = 0xFEE0_1000u64;
    dev.mmio_write(MSIX_TABLE_OFFSET, &new_addr.to_le_bytes()[..4]);
    assert!(msi.sends.lock().unwrap().is_empty());
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 1, "pending retained while entry masked");

    // A single 16-byte write installs the complete entry and unmasks it; the
    // replay sees the final address/data and fires exactly once.
    write_msix_entry(&mut dev, 0, new_addr, 0x44, 0);
    assert_eq!(&*msi.sends.lock().unwrap(), &[(0, 0x44)]);
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 0);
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

struct NoIrqSink;

impl rhetsim_kit::rhetsim_core::irq::IrqSink for NoIrqSink {
    fn raise(&self, _irq_num: u32) -> OmniResult<()> {
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> OmniResult<()> {
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        64
    }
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
fn generic_pci_host_accepts_virtio_pci_at_realize() {
    use rhetsim_kit::bus::irq_bus::IrqRouter;
    use rhetsim_kit::rhetsim_core::bus::mem_bus::MemBus;
    use rhetsim_kit::rhetsim_core::irq::{IrqLine, IrqSink};
    use rhetsim_kit::rhetsim_core::registry::UnitRegistry;
    use rhetsim_kit::unit::UnitId;

    let mut registry = UnitRegistry::new();
    let host = Arc::new(Mutex::new(PciHost::new()));
    registry.register(Box::new(FakeHostUnit {
        id: UnitId::new("host0"),
        host: Arc::clone(&host),
    }));
    let mut router = IrqRouter::new();
    let sink = Arc::new(NoIrqSink) as Arc<dyn IrqSink>;
    router.register_line(&UnitId::new("dev0"), "irq", IrqLine::new(sink, 5));
    let mem_bus = Arc::new(MemBus::new("test-mem"));
    let mut ctx = RealizeCtx {
        mem_space: None,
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
    let mut unit = VirtioPciUnit::new("dev0", "rhetsim-virtio-net", "host0", Box::new(TestBackend));
    unit.realize(&mut ctx)
        .expect("generic PciHost accepts production virtio-pci");
    let mut host = host.lock().unwrap();
    let mut id = [0u8; 4];
    assert!(host.ecam_read(rhetsim_pci::ECAM_BASE + (1 << 20), &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x1042_1af4);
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
