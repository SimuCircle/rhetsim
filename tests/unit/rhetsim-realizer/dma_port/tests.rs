use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::dma_port::{DmaPortLookup, DMA_CHUNK_BYTES, MAX_DMA_BYTES};
use rhetsim_core::error::RhetResult;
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
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().expect("ram");
        let start = offset as usize;
        let mut value = 0u64;
        for index in 0..size as usize {
            value |= u64::from(data[start + index]) << (index * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        for index in 0..size as usize {
            data[start + index] = (value >> (index * 8)) as u8;
        }
        Ok(())
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let data = self.data.read().expect("ram");
        let start = offset as usize;
        buf.copy_from_slice(&data[start..start + buf.len()]);
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        data[start..start + buf.len()].copy_from_slice(buf);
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

fn qos_adapter(profile: rhetsim_core::qos::QosProfile) -> Arc<rhetsim_core::qos::TimedQosAdapter> {
    Arc::new(rhetsim_core::qos::TimedQosAdapter::new(Box::new(
        rhetsim_core::qos::DeterministicQos::new(profile),
    )))
}

#[test]
fn failed_dma_transactions_are_not_charged_to_qos() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    use rhetsim_core::qos::{QosArbitration, QosProfile};
    let adapter = qos_adapter(QosProfile::new(10, 0, 1, QosArbitration::Fifo));

    // Translation fault.
    let (port, _translation) = translating_port(7);
    let port = port.with_qos(Arc::clone(&adapter));
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let (fault, _) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(fault.status, DmaStatus::TranslationFault);
    assert_eq!(adapter.pending_len(), 0);
    assert_eq!(adapter.next_event_ns(), None);

    // Permission fault.
    let (port, translation) = translating_port(8);
    let port = port.with_qos(Arc::clone(&adapter));
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    translation
        .map(8, 0x8000, 0x9000, 0x1000, IommuPerms::ro())
        .expect("map read-only");
    let completion = port.write(
        &DmaRequest::new(0x8000, 4, DmaDirection::Write),
        &[1, 2, 3, 4],
    );
    assert_eq!(completion.status, DmaStatus::PermissionDenied);
    assert_eq!(adapter.pending_len(), 0);

    // Security fault.
    let (secure, secure_translation) = translating_port(9);
    let secure = secure.with_qos(Arc::clone(&adapter));
    secure.attach_target(bus_with_ram(MemSecurity::Secure));
    secure_translation
        .map(9, 0x8000, 0x9000, 0x1000, IommuPerms::rw())
        .expect("map secure");
    let (completion, _) = secure.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::PermissionDenied);
    assert_eq!(adapter.pending_len(), 0);

    // Target fault.
    let (target, target_translation) = translating_port(10);
    let target = target.with_qos(Arc::clone(&adapter));
    target.attach_target(bus_with_ram(MemSecurity::NonSecure));
    target_translation
        .map(10, 0x8000, 0x9000, 0x9000, IommuPerms::rw())
        .expect("map to unmapped target");
    let (completion, _) = target.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::TargetFault);
    assert_eq!(adapter.pending_len(), 0);

    // A valid transaction is still admitted after all faults.
    let (valid, valid_translation) = translating_port(11);
    let valid = valid.with_qos(Arc::clone(&adapter));
    valid.attach_target(bus_with_ram(MemSecurity::NonSecure));
    valid_translation
        .map(11, 0x8000, 0x9000, 0x1000, IommuPerms::rw())
        .expect("map readable target");
    let (completion, _) = valid.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(adapter.pending_len(), 1);
}

#[test]
fn dma_qos_rejects_mismatched_write_length_without_charging() {
    use rhetsim_core::qos::{QosArbitration, QosProfile};
    let adapter = qos_adapter(QosProfile::new(10, 0, 0, QosArbitration::Fifo));
    let port = DmaPort::new("dev0.dma0", requester(7), None).with_qos(Arc::clone(&adapter));
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let request = DmaRequest::new(0x1000, 8, DmaDirection::Write);
    let completion = port.write(&request, &[1, 2, 3, 4]);
    assert_eq!(completion.status, DmaStatus::NotSupported);
    assert_eq!(adapter.pending_len(), 0);
    assert_eq!(port.stats().writes, 0);
}

#[test]
fn dma_qos_passes_request_and_port_priority() {
    use rhetsim_core::bus::timing_coordinator::SharedTimingModel;
    use rhetsim_core::qos::{QosArbitration, QosProfile};
    let adapter = qos_adapter(QosProfile::new(10, 0, 0, QosArbitration::StrictPriority));
    let port = DmaPort::new("dev0.dma0", requester(7), None)
        .with_qos(Arc::clone(&adapter))
        .with_qos_priority(9);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let active = DmaRequest::new(0x1000, 100, DmaDirection::Write);
    let low = DmaRequest::new(0x1000, 50, DmaDirection::Write).priority(1);
    let high_from_request = DmaRequest::new(0x1000, 50, DmaDirection::Write).priority(5);
    let default_port_priority = DmaRequest::new(0x1000, 50, DmaDirection::Write);
    assert_eq!(port.write(&active, &[0u8; 100]).status, DmaStatus::Ok);
    assert_eq!(port.write(&low, &[0u8; 50]).status, DmaStatus::Ok);
    assert_eq!(
        port.write(&high_from_request, &[0u8; 50]).status,
        DmaStatus::Ok
    );
    assert_eq!(
        port.write(&default_port_priority, &[0u8; 50]).status,
        DmaStatus::Ok
    );
    adapter.advance_ns(u64::MAX).expect("finish");
    let ids: Vec<u64> = adapter
        .drain_completions()
        .iter()
        .map(|completion| completion.id)
        .collect();
    // All four arrived at the same timestamp with port default priority 9;
    // strict priority orders id0, id3 (both 9, arrival/id tie), id2 (5), id1 (1).
    assert_eq!(ids, vec![0, 3, 2, 1]);
}

#[test]
fn dma_qos_overflow_does_not_write_memory() {
    use rhetsim_core::qos::{QosArbitration, QosProfile};
    let adapter = qos_adapter(QosProfile::new(10, 0, 1, QosArbitration::Fifo));
    let bus = bus_with_ram(MemSecurity::NonSecure);
    let port = DmaPort::new("dev0.dma0", requester(7), None).with_qos(Arc::clone(&adapter));
    port.attach_target(Arc::clone(&bus));
    let first = DmaRequest::new(0x1000, 100, DmaDirection::Write);
    let second = DmaRequest::new(0x1000, 10, DmaDirection::Write);
    let third = DmaRequest::new(0x1000, 10, DmaDirection::Write);
    assert_eq!(port.write(&first, &[0u8; 100]).status, DmaStatus::Ok);
    assert_eq!(port.write(&second, &[0xAAu8; 10]).status, DmaStatus::Ok);
    assert_eq!(
        port.write(&third, &[0xBBu8; 10]).status,
        DmaStatus::TargetFault
    );
    let data = bus
        .read_bytes(0x1000, 10, 7, SecurityWorld::Normal)
        .expect("read ram");
    assert_eq!(data, vec![0xAAu8; 10], "rejected write changed memory");
}

#[test]
fn oversized_requests_are_rejected_before_translation_and_counted() {
    let (port, _translation) = translating_port(7);
    port.attach_target(bus_with_ram(MemSecurity::NonSecure));
    let oversized = (MAX_DMA_BYTES + 1) as u64;
    let (completion, data) = port.read(&DmaRequest::new(0x8000, oversized, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::NotSupported);
    assert!(data.is_empty());
    let stats = port.stats();
    assert_eq!(
        (stats.reads, stats.writes, stats.faults, stats.bytes),
        (0, 0, 1, 0)
    );

    let payload = vec![0u8; oversized as usize];
    let completion = port.write(
        &DmaRequest::new(0x8000, oversized, DmaDirection::Write),
        &payload,
    );
    assert_eq!(completion.status, DmaStatus::NotSupported);
    let stats = port.stats();
    assert_eq!(
        (stats.reads, stats.writes, stats.faults, stats.bytes),
        (0, 0, 2, 0)
    );
}

#[test]
fn chunked_dma_round_trips_across_mapping_boundaries() {
    let first_len = 600 * 1024usize;
    let second_len = 2 * 1024 * 1024usize;
    let request_len = first_len + second_len - 256 * 1024;
    let mut bus = MemBus::new("dma-chunked");
    bus.map(Arc::new(Ram::new(first_len)), 0x1000, MemAttrs::rw(), None)
        .expect("map first");
    bus.map(
        Arc::new(Ram::new(second_len)),
        0x1000 + first_len as u64,
        MemAttrs::rw(),
        None,
    )
    .expect("map second");
    let port = DmaPort::new("dev0.dma0", requester(7), None);
    port.attach_target(Arc::new(bus));

    let payload: Vec<u8> = (0..request_len).map(|index| (index % 251) as u8).collect();
    let completion = port.write(
        &DmaRequest::new(0x1000, request_len as u64, DmaDirection::Write),
        &payload,
    );
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(completion.bytes, request_len as u64);
    let (completion, read) = port.read(&DmaRequest::new(
        0x1000,
        request_len as u64,
        DmaDirection::Read,
    ));
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(read, payload);
    assert!(request_len > DMA_CHUNK_BYTES);
    let stats = port.stats();
    assert_eq!(
        (stats.reads, stats.writes, stats.faults, stats.bytes),
        (1, 1, 0, 2 * request_len as u64)
    );
}

#[test]
fn chunk_validation_failure_has_no_partial_write() {
    let first_len = DMA_CHUNK_BYTES;
    let bus = Arc::new({
        let mut bus = MemBus::new("dma-partial");
        bus.map(Arc::new(Ram::new(first_len)), 0x1000, MemAttrs::rw(), None)
            .expect("map first");
        bus
    });
    let port = DmaPort::new("dev0.dma0", requester(7), None);
    port.attach_target(Arc::clone(&bus));
    let payload = vec![0xAAu8; DMA_CHUNK_BYTES + 16];
    let completion = port.write(
        &DmaRequest::new(0x1000, payload.len() as u64, DmaDirection::Write),
        &payload,
    );
    assert_eq!(completion.status, DmaStatus::TargetFault);
    assert_eq!(
        bus.read_bytes(0x1000, 4, 7, SecurityWorld::Normal)
            .expect("read first mapping"),
        vec![0u8; 4],
        "rejected second chunk must not leave a partial write"
    );
    let stats = port.stats();
    assert_eq!(
        (stats.reads, stats.writes, stats.faults, stats.bytes),
        (0, 0, 1, 0)
    );
}

#[test]
fn translation_chunks_split_at_mapping_boundaries() {
    let translation = Arc::new(TranslationState::new());
    translation.attach(7, DomainId(7)).expect("attach stream");
    let mut bus = MemBus::new("dma-page-map");
    bus.map(Arc::new(Ram::new(0x4000)), 0x1000, MemAttrs::rw(), None)
        .expect("map ram");
    translation
        .map(7, 0x8000, 0x9000, 0x1000, IommuPerms::rw())
        .expect("map page 1");
    translation
        .map(7, 0x9000, 0xA000, 0x2000, IommuPerms::rw())
        .expect("map page 2");
    let port = DmaPort::new("dev0.dma0", requester(7), Some(Arc::clone(&translation)));
    port.attach_target(Arc::new(bus));

    // 6 KiB starting at IOVA 0x8000 crosses the 4 KiB IOMMU mapping boundary
    // and must split into two mapped chunks instead of failing a 1 MiB chunk.
    let payload: Vec<u8> = (0..0x1800).map(|index| (index % 251) as u8).collect();
    let completion = port.write(
        &DmaRequest::new(0x8000, payload.len() as u64, DmaDirection::Write),
        &payload,
    );
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(completion.bytes, payload.len() as u64);
    let (completion, read) = port.read(&DmaRequest::new(
        0x8000,
        payload.len() as u64,
        DmaDirection::Read,
    ));
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(read, payload);

    // Dropping the second page mapping must fail pre-validation without
    // partially writing the first mapped page.
    translation.unmap(7, 0x9000, 0xA000);
    let replacement = vec![0xAAu8; 0x1800];
    let completion = port.write(
        &DmaRequest::new(0x8000, replacement.len() as u64, DmaDirection::Write),
        &replacement,
    );
    assert_eq!(completion.status, DmaStatus::TranslationFault);
    let (completion, _) = port.read(&DmaRequest::new(0x8000, 0x1800, DmaDirection::Read));
    assert_ne!(completion.status, DmaStatus::Ok, "second page is unmapped");
    // The still-mapped first page must be unchanged by the failed write.
    let (completion, first_page) = port.read(&DmaRequest::new(0x8000, 0x1000, DmaDirection::Read));
    assert_eq!(
        completion.status,
        DmaStatus::Ok,
        "first page remains mapped"
    );
    assert_eq!(&first_page[..], &payload[..0x1000]);
}

#[test]
fn target_visible_to_uses_visibility_initiator_not_stream() {
    let (port, translation) = translating_port(7);
    translation
        .map(7, 0x8000, 0x9000, 0x1000, IommuPerms::rw())
        .expect("map");
    let mut bus = MemBus::new("dma-visible-to");
    bus.map(
        Arc::new(Ram::new(0x100)),
        0x1000,
        MemAttrs::rw(),
        Some(vec![42]),
    )
    .expect("map ram");
    port.attach_target(Arc::new(bus));

    // Default visibility initiator is the requester stream (7), which the
    // mapping hides; translation still uses stream 7.
    let request = DmaRequest::new(0x8000, 4, DmaDirection::Write);
    assert_eq!(
        port.write(&request, &[1, 2, 3, 4]).status,
        DmaStatus::TargetFault
    );

    port.set_visibility_initiator(42);
    assert_eq!(port.visibility_initiator(), 42);
    assert_eq!(port.stream(), 7);
    assert_eq!(port.write(&request, &[1, 2, 3, 4]).status, DmaStatus::Ok);
    let (completion, data) = port.read(&DmaRequest::new(0x8000, 4, DmaDirection::Read));
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(data, vec![1, 2, 3, 4]);
}
