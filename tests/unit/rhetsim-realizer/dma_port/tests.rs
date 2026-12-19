use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::dma_port::DmaPortLookup;
use rhetsim_core::error::OmniResult;
use rhetsim_core::iommu::TranslationState;
use rhetsim_core::iommu::{DomainId, IommuPerms};
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::security::MemSecurity;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::UnitId;
use rhetsim_kit::DmaDirection;
use rhetsim_kit::DmaRequest;
use rhetsim_kit::DmaRequester;
use rhetsim_kit::DmaStatus;
use rhetsim_kit::{BoundarySideId, DmaPortClient, DomainPath};
use rhetsim_realizer::dma_port::*;
use std::sync::Arc;
use std::sync::RwLock as StdRwLock;

struct Ram {
    data: StdRwLock<Vec<u8>>,
}

impl Ram {
    fn new(size: usize) -> Self {
        Self {
            data: StdRwLock::new(vec![0u8; size]),
        }
    }
}

impl MemTarget for Ram {
    fn target_id(&self) -> u32 {
        1
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.data.read().expect("ram").len() as u64
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let data = self.data.read().expect("ram");
        let start = offset as usize;
        let mut value = 0u64;
        for index in 0..size as usize {
            value |= u64::from(data[start + index]) << (index * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        for index in 0..size as usize {
            data[start + index] = (value >> (index * 8)) as u8;
        }
        Ok(())
    }
}

fn bus_with_ram(security: MemSecurity) -> Arc<MemBus> {
    let mut bus = MemBus::new("sys");
    let mut attrs = MemAttrs::rw();
    attrs.security = security;
    bus.map(Arc::new(Ram::new(0x100)), 0x1000, attrs, None)
        .expect("map ram");
    Arc::new(bus)
}

fn requester(stream: u32) -> DmaRequester {
    DmaRequester {
        side: BoundarySideId::B,
        domain: DomainPath::new("dev0"),
        unit: Some(UnitId::new("dev0.npu0")),
        stream,
    }
}

fn translating_port(stream: u32) -> (DmaPort, Arc<TranslationState>) {
    let translation = Arc::new(TranslationState::new());
    translation
        .attach(stream, DomainId(stream))
        .expect("attach stream");
    (
        DmaPort::new(
            "dev0.dma0",
            requester(stream),
            Some(Arc::clone(&translation)),
        ),
        translation,
    )
}

#[test]
fn qos_shaped_port_submits_transactions_to_the_timed_adapter() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    use rhetsim_core::qos::{DeterministicQos, QosArbitration, QosProfile, TimedQosAdapter};
    // 10 GB/s, 0 latency: 100 B => 10 ns service.
    let adapter = Arc::new(TimedQosAdapter::new(Box::new(DeterministicQos::new(
        QosProfile::new(10, 0, 0, QosArbitration::Fifo),
    ))));
    let port = DmaPort::new("dev0.dma0", requester(7), None).with_qos(Arc::clone(&adapter));
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let request = DmaRequest::new(0x1000, 100, DmaDirection::Write);
    let completion = port.write(&request, &[0u8; 100]);
    assert_eq!(completion.status, DmaStatus::Ok, "traffic proceeds");
    // The transaction was admitted: next deadline is the first ready_ns.
    assert_eq!(adapter.next_event_ns(), Some(10));
    adapter.advance_ns(10).expect("advance");
    assert_eq!(adapter.take_events(), 1);
    let completions = adapter.drain_completions();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].arrival_ns, 0);
    assert_eq!(completions[0].ready_ns, 10);
    assert_eq!(completions[0].transfer_ns, 10);
    assert_eq!(completions[0].queue_delay_ns, 0);
}

#[test]
fn qos_overflow_faults_the_transaction() {
    use rhetsim_core::qos::{DeterministicQos, QosArbitration, QosProfile, TimedQosAdapter};
    // Depth 0: one active + one waiting fits (waiting never exceeds 0... the
    // planner's check is waiting > depth), so depth 1 admits one waiting and
    // rejects the second.
    let adapter = Arc::new(TimedQosAdapter::new(Box::new(DeterministicQos::new(
        QosProfile::new(10, 0, 1, QosArbitration::Fifo),
    ))));
    let port = DmaPort::new("dev0.dma0", requester(7), None).with_qos(Arc::clone(&adapter));
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let first = DmaRequest::new(0x1000, 100, DmaDirection::Write);
    let second = DmaRequest::new(0x1000, 10, DmaDirection::Write);
    let third = DmaRequest::new(0x1000, 10, DmaDirection::Write);
    assert_eq!(port.write(&first, &[0u8; 100]).status, DmaStatus::Ok);
    assert_eq!(port.write(&second, &[0u8; 10]).status, DmaStatus::Ok);
    assert_eq!(
        port.write(&third, &[0u8; 10]).status,
        DmaStatus::TargetFault,
        "queue overflow maps into the existing fault model"
    );
}

#[test]
fn identity_port_reads_and_writes() {
    let port = DmaPort::new("dev0.dma0", requester(7), None);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let request = DmaRequest::new(0x1000, 4, DmaDirection::Write);
    let completion = port.write(&request, &[1, 2, 3, 4]);
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(completion.pa, 0x1000);
    assert_eq!(completion.bytes, 4);
    let (completion, data) = port.read(&DmaRequest::new(0x1000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(data, vec![1, 2, 3, 4]);
    let stats = port.stats();
    assert_eq!(
        (stats.reads, stats.writes, stats.faults, stats.bytes),
        (1, 1, 0, 8)
    );
}

#[test]
fn translation_port_maps_iova() {
    let (port, translation) = translating_port(7);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    translation
        .map(7, 0x8000, 0x9000, 0x1000, IommuPerms::rw())
        .expect("map");
    let completion = port.write(
        &DmaRequest::new(0x8004, 4, DmaDirection::Write),
        &[9, 8, 7, 6],
    );
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(completion.pa, 0x1004);
    let (completion, data) = port.read(&DmaRequest::new(0x8004, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(data, vec![9, 8, 7, 6]);
}

#[test]
fn unmapped_iova_is_a_translation_fault() {
    let (port, _translation) = translating_port(7);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let (completion, data) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::TranslationFault);
    assert!(data.is_empty());
    assert_eq!(port.stats().faults, 1);
}

#[test]
fn write_only_mapping_denies_reads() {
    let (port, translation) = translating_port(7);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    translation
        .map(7, 0x8000, 0x9000, 0x1000, IommuPerms::wo())
        .expect("map");
    let (completion, _) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::PermissionDenied);
}

#[test]
fn target_miss_is_a_target_fault() {
    let (port, translation) = translating_port(7);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    translation
        .map(7, 0x8000, 0x9000, 0x9000, IommuPerms::rw())
        .expect("map");
    let (completion, _) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::TargetFault);
}

#[test]
fn unbound_port_is_not_ready() {
    let port = DmaPort::new("dev0.dma0", requester(7), None);
    let (completion, _) = port.read(&DmaRequest::new(0x1000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::NotReady);
}

#[test]
fn reset_disables_the_port_and_invalidates_its_stream() {
    let (port, translation) = translating_port(7);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    translation
        .map(7, 0x8000, 0x9000, 0x1000, IommuPerms::rw())
        .expect("map");
    port.reset();
    assert!(!port.is_enabled());
    let (completion, _) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::Reset);
    port.enable();
    let (completion, _) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::TranslationFault);
    translation
        .attach(7, DomainId(7))
        .expect("re-attach after reset");
    let (completion, _) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::Ok);
}

#[test]
fn secure_memory_rejects_the_normal_world() {
    let port = DmaPort::new("dev0.dma0", requester(7), None);
    port.attach_target(bus_with_ram(MemSecurity::Secure));
    let (completion, _) = port.read(&DmaRequest::new(0x1000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::PermissionDenied);
    let mut request = DmaRequest::new(0x1000, 4, DmaDirection::Read);
    request.world = SecurityWorld::Secure;
    let (completion, _) = port.read(&request);
    assert_eq!(completion.status, DmaStatus::Ok);
}

#[test]
fn registry_and_client_share_one_port() {
    let port = Arc::new(DmaPort::new("dev0.dma0", requester(7), None));
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let mut registry = DmaPortRegistry::new();
    registry.insert(Arc::clone(&port));
    assert_eq!(registry.len(), 1);
    assert_eq!(registry.ids().collect::<Vec<_>>(), vec!["dev0.dma0"]);
    let lookup: Arc<dyn DmaPortLookup> = Arc::new(registry);
    let client = DmaPortClient::new(lookup, "dev0.dma0");
    client
        .write_u32(0x1000, 0x1234_5678, SecurityWorld::Normal)
        .expect("write");
    assert_eq!(
        client
            .read_u32(0x1000, SecurityWorld::Normal)
            .expect("read"),
        0x1234_5678
    );
    assert_eq!(port.stats().writes, 1);
    assert_eq!(port.stats().reads, 1);
}
