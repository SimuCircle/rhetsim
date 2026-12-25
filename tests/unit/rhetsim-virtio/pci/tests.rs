use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::prelude::Unit;
use rhetsim_kit::rhetsim_core::irq::MsiDesc;
use rhetsim_kit::rhetsim_core::irq::MsiSender;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::RealizeCtx;
use rhetsim_kit::unit::UnitId;
use rhetsim_pci::PciFunction;
use rhetsim_pci::PciHost;
use rhetsim_virtio::pci::*;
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
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let data = self.data.lock().unwrap();
        let start = addr as usize;
        let end = start
            .checked_add(len)
            .ok_or_else(|| RhetError::InvalidConfig("guest read overflow".into()))?;
        data.get(start..end)
            .map(|slice| slice.to_vec())
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    fn write_guest(&self, addr: u64, bytes: &[u8]) -> RhetResult<()> {
        let mut data = self.data.lock().unwrap();
        let start = addr as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or_else(|| RhetError::InvalidConfig("guest write overflow".into()))?;
        let slice = data
            .get_mut(start..end)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        slice.copy_from_slice(bytes);
        Ok(())
    }
}

struct NoMsi;

impl MsiSender for NoMsi {
    fn send_msi(&self, _desc: &MsiDesc) -> RhetResult<()> {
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
    ) -> RhetResult<Option<u32>> {
        Ok(Some(0))
    }

    fn reset(&mut self) {}
}

struct DeferredBackend {
    pending: bool,
}

impl VirtioBackend for DeferredBackend {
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
        if self.pending {
            self.pending = false;
            Ok(Some(4))
        } else {
            self.pending = true;
            Ok(None)
        }
    }

    fn reset(&mut self) {
        self.pending = false;
    }

    fn has_pending(&self) -> bool {
        self.pending
    }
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
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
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
fn msix_table_update_does_not_replay_while_function_masked() {
    let (mut dev, msi) = msix_device();
    // Enable + function mask; an unmasked addressed table entry is installed
    // while the function mask is active.
    dev.config_write(0x42, 2, 0xC000);
    write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 0);
    dev.signal_vector(0);
    assert!(
        msi.sends.lock().unwrap().is_empty(),
        "function-masked: table update must not replay"
    );
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 1, "vector 0 remains pending");

    // Updating the table entry to a new descriptor while still masked must
    // keep the pending bit and not deliver.
    write_msix_entry(&mut dev, 0, 0xFEE0_1000, 0x44, 0);
    assert!(msi.sends.lock().unwrap().is_empty());

    // Clearing the function mask replays the pending vector with the latest
    // table entry.
    dev.config_write(0x42, 2, 0x8000);
    assert_eq!(&*msi.sends.lock().unwrap(), &[(0, 0x44)]);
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
fn pba_is_read_only_and_entry_update_replays_pending() {
    let (mut dev, msi) = msix_device();
    write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x30, 1);
    dev.signal_vector(0);
    // Guest PBA writes are ignored: pending stays set and nothing is sent.
    let mut clear = [0u8; 8];
    clear[0] = 1;
    assert!(dev.mmio_write(MSIX_PBA_OFFSET, &clear));
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 1);
    assert!(msi.sends.lock().unwrap().is_empty());

    // Updating and unmasking the entry replays the pending vector with the
    // new address/data and clears the pending bit on delivery.
    write_msix_entry(&mut dev, 0, 0xFEE0_1000, 0x44, 0);
    assert_eq!(&*msi.sends.lock().unwrap(), &[(0, 0x44)]);
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 0);
}

#[test]
fn pending_on_unaddressed_entry_replays_when_entry_is_addressed() {
    let (mut dev, msi) = msix_device();
    // Entry is unmasked but has no message address, so the vector pends.
    write_msix_entry(&mut dev, 0, 0, 0x30, 0);
    dev.signal_vector(0);
    assert!(msi.sends.lock().unwrap().is_empty());
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 1);

    // Writing the complete entry without a mask transition still replays.
    write_msix_entry(&mut dev, 0, 0xFEE0_0000, 0x44, 0);
    assert_eq!(&*msi.sends.lock().unwrap(), &[(0, 0x44)]);
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba[0] & 1, 0);
}

struct FakeHostUnit {
    id: UnitId,
    host: Arc<Mutex<PciHost>>,
}

struct NoIrqSink;

impl rhetsim_kit::rhetsim_core::irq::IrqSink for NoIrqSink {
    fn raise(&self, _irq_num: u32) -> RhetResult<()> {
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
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
}

rhetsim_kit::unit::unit_capabilities! {
    FakeHostUnit {
        shared<std::sync::Mutex<PciHost>>: |this| {
            Some(Arc::clone(&this.host))
        },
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
        mem_bus: Some(mem_bus),
        hart_id: None,
        initiator_id: 0,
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

fn common_u16(dev: &VirtioPci, offset: u64) -> u16 {
    u16::from(dev.common_read_byte(offset)) | (u16::from(dev.common_read_byte(offset + 1)) << 8)
}

fn write_common_u16(dev: &mut VirtioPci, offset: u64, value: u16) {
    dev.common_write_byte(offset, value as u8);
    dev.common_write_byte(offset + 1, (value >> 8) as u8);
}

fn write_common_u64(dev: &mut VirtioPci, offset: u64, value: u64) {
    for (index, byte) in value.to_le_bytes().into_iter().enumerate() {
        dev.common_write_byte(offset + index as u64, byte);
    }
}

fn write_driver_features(dev: &mut VirtioPci, low: u32, high: u32) {
    dev.common_write_byte(0x08, 0); // driver_feature_select = low word
    for (index, byte) in low.to_le_bytes().into_iter().enumerate() {
        dev.common_write_byte(0x0c + index as u64, byte);
    }
    dev.common_write_byte(0x08, 1); // driver_feature_select = high word
    for (index, byte) in high.to_le_bytes().into_iter().enumerate() {
        dev.common_write_byte(0x0c + index as u64, byte);
    }
}

#[test]
fn queue_size_is_writable_before_enable() {
    let mut dev = make_device();
    dev.common_write_byte(0x16, 0); // queue_select = 0
    assert_eq!(common_u16(&dev, 0x18), 128, "default queue maximum");
    dev.common_write_byte(0x18, 0x40);
    dev.common_write_byte(0x19, 0x00); // 64 entries
    assert_eq!(common_u16(&dev, 0x18), 64);

    dev.common_write_byte(0x1c, 1); // queue_enable
    dev.common_write_byte(0x18, 0x20); // ignored once the queue is active
    assert_eq!(common_u16(&dev, 0x18), 64);
}

#[test]
fn queue_size_rejects_zero_non_power_of_two_and_oversized_values() {
    let mut dev = make_device();
    dev.common_write_byte(0x16, 0);
    for (low, high) in [(0x00u8, 0x00u8), (0x03, 0x00), (0x06, 0x00), (0x00, 0x01)] {
        dev.common_write_byte(0x18, low);
        dev.common_write_byte(0x19, high);
        assert_eq!(
            common_u16(&dev, 0x18),
            128,
            "invalid size {:#06x} must be ignored",
            u16::from(low) | (u16::from(high) << 8)
        );
    }
    dev.common_write_byte(0x18, 0x10);
    dev.common_write_byte(0x19, 0x00);
    assert_eq!(common_u16(&dev, 0x18), 16);
    dev.common_write_byte(0x1c, 1);
    assert_eq!(dev.common_read_byte(0x1c), 1);
}

struct FeatureRecordingBackend {
    features: u64,
    negotiated: Arc<Mutex<Option<u64>>>,
}

impl VirtioBackend for FeatureRecordingBackend {
    fn device_type(&self) -> u16 {
        1
    }
    fn class_code(&self) -> u32 {
        0x0200_0000
    }
    fn features(&self) -> u64 {
        self.features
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
    fn negotiate_features(&mut self, features: u64) -> RhetResult<()> {
        rhetsim_virtio_api::validate_negotiated_features(self.features, features)?;
        *self.negotiated.lock().unwrap() = Some(features);
        Ok(())
    }
    fn reset(&mut self) {}
}

#[test]
fn feature_negotiation_reaches_backend_and_rejects_invalid_sets() {
    let mem: Arc<dyn GuestMem> = Arc::new(TestMem::new(0x1000));
    let msi: Arc<dyn MsiSender> = Arc::new(NoMsi);
    let negotiated = Arc::new(Mutex::new(None));
    let offered = VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX;
    let backend = FeatureRecordingBackend {
        features: offered,
        negotiated: Arc::clone(&negotiated),
    };
    let mut dev = VirtioPci::new((0, 1, 0), Box::new(backend), mem, msi);

    // EVENT_IDX is accepted when offered and delivered to the backend.
    write_driver_features(&mut dev, 1 << 29, 1);
    dev.common_write_byte(0x14, 0x0f);
    assert_eq!(dev.common_read_byte(0x14), 0x0f);
    assert_eq!(*negotiated.lock().unwrap(), Some(offered));

    // Unsupported feature bit rejects FEATURES_OK and DRIVER_OK.
    dev.common_write_byte(0x14, 0);
    *negotiated.lock().unwrap() = None;
    write_driver_features(&mut dev, (1 << 29) | (1 << 5), 1);
    dev.common_write_byte(0x14, 0x0f);
    assert_eq!(dev.common_read_byte(0x14), 0x03);
    assert_eq!(*negotiated.lock().unwrap(), None);

    // Missing VERSION_1 rejects FEATURES_OK.
    dev.common_write_byte(0x14, 0);
    write_driver_features(&mut dev, 1 << 29, 0);
    dev.common_write_byte(0x14, 0x0f);
    assert_eq!(dev.common_read_byte(0x14), 0x03);
    assert_eq!(*negotiated.lock().unwrap(), None);

    // DRIVER_OK cannot stand without FEATURES_OK.
    dev.common_write_byte(0x14, 0);
    write_driver_features(&mut dev, 1 << 29, 1);
    dev.common_write_byte(0x14, 0x07);
    assert_eq!(dev.common_read_byte(0x14), 0x03);
    assert_eq!(*negotiated.lock().unwrap(), None);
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
    fn send_msi(&self, _desc: &MsiDesc) -> RhetResult<()> {
        Ok(())
    }

    fn set_irq_line(&self, gsi: u32, level: bool) -> RhetResult<()> {
        self.lines.lock().unwrap().push((gsi, level));
        Ok(())
    }
}

#[test]
fn intx_asserts_until_the_isr_is_read() {
    let recorder = Arc::new(RecordingMsi::default());
    let mem: Arc<dyn GuestMem> = Arc::new(TestMem::new(0x1000));
    let mut dev = VirtioPci::new((0, 1, 0), Box::new(TestBackend), mem, recorder.clone());
    // Host assigns the INTx GSI; the guest can change Interrupt Line but it
    // must not reroute interrupts.
    dev.set_interrupt_line(16);
    assert_eq!(dev.config_read(0x3d, 1), 1); // INTA#
    dev.config_write(0x3c, 1, 17); // Guest writes Interrupt Line = 17.
    assert_eq!(dev.config_read(0x3c, 1), 17);
    dev.signal_vector(VIRTIO_MSI_NO_VECTOR);
    dev.signal_vector(VIRTIO_MSI_NO_VECTOR);
    assert_eq!(&*recorder.lines.lock().unwrap(), &[(16, true)]);

    let mut isr = [0u8; 1];
    assert!(dev.mmio_read(ISR_OFFSET, &mut isr));
    assert_eq!(&*recorder.lines.lock().unwrap(), &[(16, true), (16, false)]);
}

#[test]
fn notify_requires_driver_ok_and_features_ok() {
    let mem = Arc::new(TestMem::new(0x1000));
    let msi: Arc<dyn MsiSender> = Arc::new(NoMsi);
    let mut dev = VirtioPci::new((0, 1, 0), Box::new(TestBackend), mem.clone(), msi);
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x400u64.to_le_bytes());
    desc.extend_from_slice(&4u32.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    mem.write_guest(0x100, &desc).unwrap();
    mem.write_guest(0x202, &1u16.to_le_bytes()).unwrap();
    mem.write_guest(0x204, &0u16.to_le_bytes()).unwrap();

    write_common_u16(&mut dev, 0x16, 0);
    write_common_u16(&mut dev, 0x18, 4);
    write_common_u64(&mut dev, 0x20, 0x100);
    write_common_u64(&mut dev, 0x28, 0x200);
    write_common_u64(&mut dev, 0x30, 0x300);
    dev.common_write_byte(0x1c, 1);
    assert!(dev.mmio_write(0x1000, &0u16.to_le_bytes()));
    assert_eq!(
        u16::from_le_bytes(mem.read_guest(0x302, 2).unwrap().try_into().unwrap()),
        0
    );

    write_driver_features(&mut dev, 0, 1);
    dev.common_write_byte(0x14, 0x0f);
    assert_eq!(dev.common_read_byte(0x14), 0x0f);
    assert!(dev.mmio_write(0x1000, &0u16.to_le_bytes()));
    assert_eq!(
        u16::from_le_bytes(mem.read_guest(0x302, 2).unwrap().try_into().unwrap()),
        1
    );
}

#[test]
fn production_virtio_pci_supports_slot_attachment_and_power_gate() {
    use rhetsim_kit::bus::irq_bus::IrqRouter;
    use rhetsim_kit::rhetsim_core::bus::mem_bus::MemBus;
    use rhetsim_kit::rhetsim_core::registry::UnitRegistry;
    use rhetsim_kit::unit::{SlotBinding, SlotEndpointCapability, UnitPowerState};

    let mut host = PciHost::with_ecam_base(0x3000_0000);
    let bdf = (1, 0, 0);
    host.declare_slot(bdf, Some((0x4000_0000, 0x4000)), true)
        .expect("declare slot");
    let registry = UnitRegistry::new();
    let mut router = IrqRouter::new();
    let mem_bus = Arc::new(MemBus::new("test-mem"));
    let mut ctx = RealizeCtx {
        mem_bus: Some(mem_bus),
        hart_id: None,
        initiator_id: 0,
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        irq_router: &mut router,
        registry: &registry,
        shared_providers: &[],
        shared_timers: &[],
        world: SecurityWorld::Normal,
    };
    let binding = SlotBinding {
        bdf: Some(bdf),
        intx: Some(32),
        window: Some((0x4000_0000, 0x4000)),
        guest_requests: true,
    };
    let mut unit: Box<dyn Unit> = Box::new(VirtioPciUnit::new(
        "dev0",
        "rhetsim-io-virtio-blk-pci",
        "ignored-in-slot-mode",
        Box::new(TestBackend),
    ));
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .prepare_slot(&binding)
        .expect("prepare slot");
    unit.realize(&mut ctx).expect("slot realize");
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .attach(&mut host, &binding)
        .expect("slot attach");

    let endpoint = 0x3000_0000 + (1 << 20);
    let mut id = [0u8; 4];
    // Present but powered off: hidden.
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);

    unit.set_power(UnitPowerState::On).expect("unit power on");
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .set_power(&mut host, &binding, true)
        .expect("slot power on");
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x1042_1af4);
    assert!(host.ecam_write(endpoint + 0x10, &0x4000_0000u32.to_le_bytes()));
    assert!(host.ecam_read(endpoint + 0x10, &mut id));
    assert_eq!(u32::from_le_bytes(id) & !0xf, 0x4000_0000);

    unit.set_power(UnitPowerState::Off).expect("unit power off");
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .set_power(&mut host, &binding, false)
        .expect("slot power off");
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);

    unit.set_power(UnitPowerState::On).expect("unit power on");
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .set_power(&mut host, &binding, true)
        .expect("slot power on");
    assert!(host.ecam_read(endpoint + 0x10, &mut id));
    assert_eq!(u32::from_le_bytes(id) & !0xf, 0);
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .detach(&mut host, &binding)
        .expect("slot detach");
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);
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
fn randomized_config_and_mmio_accesses_do_not_panic() {
    let (mut dev, _msi) = msix_device();
    let mut rng = Lcg(0x7063_6966_757a_7a31);
    let sizes = [1usize, 2, 4];
    for _ in 0..512 {
        let size = sizes[(rng.next() as usize) % sizes.len()];
        match rng.next() % 5 {
            0 => {
                let offset = (rng.next() as usize) % 0x100;
                let _ = dev.config_read(offset, size);
            }
            1 => {
                let offset = (rng.next() as usize) % 0x100;
                dev.config_write(offset, size, rng.next() as u32);
            }
            2 => {
                let offset = rng.next() % 0x100;
                let _ = dev.common_read_byte(offset);
            }
            3 => {
                let offset = rng.next() % 0x100;
                dev.common_write_byte(offset, rng.next() as u8);
            }
            _ => {
                let offset = rng.next() % 0x2000;
                let mut data = [0u8; 8];
                let len = (rng.next() as usize) % 8 + 1;
                let _ = dev.mmio_read(offset, &mut data[..len]);
                let _ = dev.mmio_write(offset, &data[..len]);
            }
        }
    }
}

#[test]
fn host_poll_retries_pending_async_backend() {
    let mem = Arc::new(TestMem::new(0x1000));
    let msi: Arc<dyn MsiSender> = Arc::new(NoMsi);
    let mut dev = VirtioPci::new(
        (0, 1, 0),
        Box::new(DeferredBackend { pending: false }),
        mem.clone(),
        msi,
    );
    let mut desc = Vec::new();
    desc.extend_from_slice(&0x400u64.to_le_bytes());
    desc.extend_from_slice(&4u32.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    mem.write_guest(0x100, &desc).unwrap();
    mem.write_guest(0x202, &1u16.to_le_bytes()).unwrap();
    mem.write_guest(0x204, &0u16.to_le_bytes()).unwrap();

    write_common_u16(&mut dev, 0x16, 0);
    write_common_u16(&mut dev, 0x18, 4);
    write_common_u64(&mut dev, 0x20, 0x100);
    write_common_u64(&mut dev, 0x28, 0x200);
    write_common_u64(&mut dev, 0x30, 0x300);
    dev.common_write_byte(0x1c, 1);
    write_driver_features(&mut dev, 0, 1);
    dev.common_write_byte(0x14, 0x0f);

    // First kick submits asynchronously (backend returns None): no completion.
    assert!(dev.mmio_write(0x1000, &0u16.to_le_bytes()));
    assert_eq!(
        u16::from_le_bytes(mem.read_guest(0x302, 2).unwrap().try_into().unwrap()),
        0
    );

    // Host poll retries the pending backend and publishes the used entry.
    dev.poll_rx();
    assert_eq!(
        u16::from_le_bytes(mem.read_guest(0x302, 2).unwrap().try_into().unwrap()),
        1
    );
    let used = mem.read_guest(0x304, 8).unwrap();
    assert_eq!(u32::from_le_bytes(used[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(used[4..8].try_into().unwrap()), 4);
}

#[test]
fn pci_flr_and_status_zero_reset_all_device_selects() {
    let (mut dev, _msi) = msix_device();
    assert_ne!(dev.config_read(0xa4, 4) & (1 << 28), 0, "FLR capable");
    dev.config_write(0x04, 2, 0x2);
    dev.common_write_byte(0x00, 1);
    dev.common_write_byte(0x10, 2);
    dev.common_write_byte(0x14, 1);
    dev.common_write_byte(0x16, 1);

    dev.config_write(0xa8, 2, 0x8000);
    assert_eq!(dev.config_read(0xa8, 2) & 0x8000, 0, "FLR self clears");
    assert_eq!(dev.config_read(0x04, 2), 0, "FLR clears PCI command");
    assert_eq!(dev.common_read_byte(0x00), 0);
    assert_eq!(dev.common_read_byte(0x10), 0xff);
    assert_eq!(dev.common_read_byte(0x14), 0);
    assert_eq!(dev.common_read_byte(0x16), 0);

    dev.common_write_byte(0x00, 1);
    dev.common_write_byte(0x10, 2);
    dev.common_write_byte(0x14, 1);
    dev.common_write_byte(0x16, 1);
    dev.common_write_byte(0x14, 0);
    assert_eq!(dev.common_read_byte(0x00), 0);
    assert_eq!(dev.common_read_byte(0x10), 0xff);
    assert_eq!(dev.common_read_byte(0x14), 0);
    assert_eq!(dev.common_read_byte(0x16), 0);
}

#[test]
fn slot_detach_clears_asserted_intx_before_dropping_sender() {
    use rhetsim_kit::bus::irq_bus::IrqRouter;
    use rhetsim_kit::rhetsim_core::bus::mem_bus::MemBus;
    use rhetsim_kit::rhetsim_core::irq::IrqSink;
    use rhetsim_kit::rhetsim_core::mem::{MemAttrs, MemTarget};
    use rhetsim_kit::rhetsim_core::registry::UnitRegistry;
    use rhetsim_kit::sync::MutexExt;
    use rhetsim_kit::unit::{SlotBinding, SlotEndpointCapability, UnitPowerState};

    struct SlotDetachBackend;

    impl VirtioBackend for SlotDetachBackend {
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

    let ram = Arc::new(rhetsim_mem_dram::Dram::new("slot-ram", 0x4000));
    let mut desc = Vec::with_capacity(16);
    desc.extend_from_slice(&0x400u64.to_le_bytes());
    desc.extend_from_slice(&16u32.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    desc.extend_from_slice(&0u16.to_le_bytes());
    ram.write_bytes(0x100, &desc).unwrap();
    ram.write_bytes(0x200, &[0u8; 8]).unwrap();
    ram.write_bytes(0x202, &1u16.to_le_bytes()).unwrap();
    ram.write_bytes(0x204, &0u16.to_le_bytes()).unwrap();
    ram.write_bytes(0x300, &[0u8; 8]).unwrap();

    let mut bus = MemBus::new("test-mem");
    let target: Arc<dyn MemTarget> = ram;
    bus.map(target, 0, MemAttrs::rw(), None).expect("map ram");
    let mem_bus = Arc::new(bus);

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
    let registry = UnitRegistry::new();
    let mut router = IrqRouter::new();
    let mut ctx = RealizeCtx {
        mem_bus: Some(mem_bus),
        hart_id: None,
        initiator_id: 0,
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        irq_router: &mut router,
        registry: &registry,
        shared_providers: &[],
        shared_timers: &[],
        world: SecurityWorld::Normal,
    };
    let mut unit: Box<dyn Unit> = Box::new(VirtioPciUnit::new(
        "dev0",
        "rhetsim-io-virtio-blk-pci",
        "ignored-in-slot-mode",
        Box::new(SlotDetachBackend),
    ));
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .prepare_slot(&binding)
        .expect("prepare slot");
    unit.realize(&mut ctx).expect("slot realize");
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .attach(&mut host, &binding)
        .expect("slot attach");
    unit.set_power(UnitPowerState::On).expect("unit power on");
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .set_power(&mut host, &binding, true)
        .expect("slot power on");

    let endpoint = 0x3000_0000 + (1 << 20);
    assert!(host.ecam_write(endpoint + 0x10, &0x4000_0000u32.to_le_bytes()));
    assert!(host.ecam_write(endpoint + 0x14, &0u32.to_le_bytes()));
    assert!(host.ecam_write(endpoint + 0x04, &0x0002u16.to_le_bytes()));
    let bar = 0x4000_0000;
    assert!(host.mmio_write(bar + 0x16, &0u16.to_le_bytes()));
    assert!(host.mmio_write(bar + 0x18, &8u16.to_le_bytes()));
    assert!(host.mmio_write(bar + 0x20, &0x100u64.to_le_bytes()));
    assert!(host.mmio_write(bar + 0x28, &0x200u64.to_le_bytes()));
    assert!(host.mmio_write(bar + 0x30, &0x300u64.to_le_bytes()));
    assert!(host.mmio_write(bar + 0x1c, &[1]));
    assert!(host.mmio_write(bar + 0x08, &[1, 0, 0, 0]));
    assert!(host.mmio_write(bar + 0x0c, &[1, 0, 0, 0]));
    assert!(host.mmio_write(bar + 0x14, &[0x0f]));
    assert!(host.mmio_write(bar + 0x1000, &0u16.to_le_bytes()));
    assert_eq!(&*sink.events.lock_or_recover(), &[(32, true)]);

    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .detach(&mut host, &binding)
        .expect("slot detach");
    assert_eq!(
        &*sink.events.lock_or_recover(),
        &[(32, true), (32, false)],
        "detach must deassert INTx before the deferred sender is dropped"
    );
    unit.capability_mut::<SlotEndpointCapability>()
        .expect("slot endpoint capability")
        .detach(&mut host, &binding)
        .expect("second slot detach");
    assert_eq!(&*sink.events.lock_or_recover(), &[(32, true), (32, false)]);
}

#[test]
fn msix_table_pba_padding_and_capability_reserved_bits_are_ignored() {
    let (mut dev, msi) = msix_device();
    write_msix_entry(&mut dev, 3, 0xFEE0_0000, 0x33, 0);

    // Reads/writes in the padding after the four implemented table entries
    // read zero and never create or modify a vector.
    let mut padding = [0xFFu8; 16];
    assert!(dev.mmio_read(MSIX_TABLE_OFFSET + 4 * 16, &mut padding));
    assert!(
        padding.iter().all(|&byte| byte == 0),
        "table padding must read zero: {padding:?}"
    );
    assert!(dev.mmio_write(MSIX_TABLE_OFFSET + 4 * 16, &[0xAA; 16]));
    dev.signal_vector(4);
    assert!(msi.sends.lock().unwrap().is_empty());

    // A spanning access that starts in the last implemented entry and ends in
    // padding updates only the implemented entry bytes.
    let mut span = [0u8; 20];
    span[0..8].copy_from_slice(&0xFEE0_1000u64.to_le_bytes());
    span[8..12].copy_from_slice(&0x44u32.to_le_bytes());
    span[12..16].copy_from_slice(&0u32.to_le_bytes());
    span[16..20].copy_from_slice(&[0xEE; 4]);
    assert!(dev.mmio_write(MSIX_TABLE_OFFSET + 3 * 16, &span));
    let mut entry = [0u8; 16];
    assert!(dev.mmio_read(MSIX_TABLE_OFFSET + 3 * 16, &mut entry));
    assert_eq!(&entry[0..8], &0xFEE0_1000u64.to_le_bytes());
    assert_eq!(&entry[8..12], &0x44u32.to_le_bytes());
    assert_eq!(&entry[12..16], &0u32.to_le_bytes());
    let mut tail = [0xFFu8; 4];
    assert!(dev.mmio_read(MSIX_TABLE_OFFSET + 4 * 16, &mut tail));
    assert_eq!(tail, [0; 4]);

    // PBA padding beyond the single pending u64 reads zero; writes are
    // ignored (PBA is read-only).
    let mut pba_pad = [0xFFu8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET + 8, &mut pba_pad));
    assert_eq!(pba_pad, [0; 8]);
    assert!(dev.mmio_write(MSIX_PBA_OFFSET + 8, &[0xFF; 8]));
    let mut pba = [0u8; 8];
    assert!(dev.mmio_read(MSIX_PBA_OFFSET, &mut pba));
    assert_eq!(pba, [0; 8]);

    // Capability header bytes and reserved Message Control bits stay
    // read-only; only enable/function-mask bits are writable.
    dev.config_write(0x40, 2, 0xffff);
    assert_eq!(dev.config_read(0x40, 2), 0x5011);
    dev.config_write(0x42, 2, 0xffff);
    assert_eq!(dev.config_read(0x42, 2) & 0x03ff, 3, "table size");
    assert_eq!(dev.config_read(0x42, 2) & 0xc000, 0xc000);
    dev.config_write(0x42, 2, 0x0000);
    assert_eq!(
        dev.config_read(0x42, 2) & 0x03ff,
        3,
        "table size after disable"
    );
}
