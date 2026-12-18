//! Boundary-owned DMA port runtime (moved from `rhetsim-kit`).
//!
//! A DMA port is the only cross-domain data path for a device: the requester
//! side names the domain that issues the accesses, the target side names the
//! domain whose memory bus serves them. Translation is optional; without a
//! [`TranslationState`] the port is an identity window.
//!
//! The port checks security attributes and `visible_to` filters on the target
//! bus using the requester stream as the initiator id. v1 completes
//! synchronously and reports faults through [`DmaStatus`]. Components only
//! see the [`DmaPortClient`] handle and the core [`DmaPortLookup`] contract.

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::dma_port::{DmaFault, DmaPortLookup};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::host::HostMemory;
use rhetsim_core::iommu::IommuAccess;
use rhetsim_core::iommu::TranslationState;
use rhetsim_core::qos::TimedQosAdapter;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::sync::RwLockExt;
use rhetsim_kit::{DmaCompletion, DmaDirection, DmaPortStats, DmaRequest, DmaRequester, DmaStatus};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Where a DMA port's translated accesses land.
enum DmaTarget {
    /// Domain-local memory bus (visibility and security checks apply).
    MemBus(Arc<MemBus>),
    /// Host-owned machine memory (for example a KVM guest RAM slot).
    HostMemory(Arc<dyn HostMemory>),
}

/// Boundary-owned DMA port.
pub struct DmaPort {
    id: String,
    requester: DmaRequester,
    /// Effective requester stream/endpoint id; host adapters may rebind it
    /// once a runtime PCI BDF determines the VIOT endpoint id.
    stream: AtomicU32,
    translation: Option<Arc<TranslationState>>,
    target: RwLock<Option<Arc<DmaTarget>>>,
    enabled: AtomicBool,
    qos: Option<Arc<TimedQosAdapter>>,
    reads: AtomicU64,
    writes: AtomicU64,
    faults: AtomicU64,
    bytes: AtomicU64,
}

impl DmaPort {
    /// Create a port; `translation` is `None` for identity windows.
    pub fn new(
        id: impl Into<String>,
        requester: DmaRequester,
        translation: Option<Arc<TranslationState>>,
    ) -> Self {
        let stream = AtomicU32::new(requester.stream);
        Self {
            id: id.into(),
            requester,
            stream,
            translation,
            target: RwLock::new(None),
            enabled: AtomicBool::new(true),
            qos: None,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            faults: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        }
    }

    /// Port id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Requester identity.
    pub fn requester(&self) -> &DmaRequester {
        &self.requester
    }

    /// Shared translation state, if this port translates.
    pub fn translation(&self) -> Option<&Arc<TranslationState>> {
        self.translation.as_ref()
    }

    /// Effective requester stream/endpoint id.
    pub fn stream(&self) -> u32 {
        self.stream.load(Ordering::Acquire)
    }

    /// Rebind the requester stream/endpoint id.
    pub fn set_stream(&self, stream: u32) {
        self.stream.store(stream, Ordering::Release);
    }

    /// Bind the target domain's memory bus.
    pub fn attach_target(&self, bus: Arc<MemBus>) {
        *self.target.write_or_recover() = Some(Arc::new(DmaTarget::MemBus(bus)));
    }

    /// Bind a host-owned machine memory target (KVM guest RAM).
    pub fn attach_host_memory(&self, memory: Arc<dyn HostMemory>) {
        *self.target.write_or_recover() = Some(Arc::new(DmaTarget::HostMemory(memory)));
    }

    /// Whether a target bus is bound.
    pub fn has_target(&self) -> bool {
        self.target.read_or_recover().is_some()
    }

    /// Disable the port and invalidate its translation stream (function
    /// reset scope).
    pub fn reset(&self) {
        self.enabled.store(false, Ordering::Release);
        if let Some(translation) = &self.translation {
            translation.reset_stream(self.stream());
        }
    }

    /// Re-enable a reset port.
    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Release);
    }

    /// Whether the port accepts accesses.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Attach the boundary's timed QoS adapter; every successful DMA
    /// transaction then shapes fabric timing through it.
    pub fn with_qos(mut self, adapter: Arc<TimedQosAdapter>) -> Self {
        self.qos = Some(adapter);
        self
    }

    /// Port counters.
    pub fn stats(&self) -> DmaPortStats {
        DmaPortStats {
            reads: self.reads.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
            faults: self.faults.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        }
    }

    /// Read `request.len` bytes at `request.iova`.
    pub fn read(&self, request: &DmaRequest) -> (DmaCompletion, Vec<u8>) {
        let len = match self.prepare(request.len) {
            Ok(len) => len,
            Err(status) => return (self.fault_status(request, status, 0), Vec::new()),
        };
        // Shape fabric timing: the transaction is admitted to the boundary's
        // timed QoS adapter (queue overflow faults the access).
        if let Some(qos) = &self.qos {
            if let Err(error) = qos.submit(request.len, 0) {
                return (
                    self.fault_status(request, bus_status(&error), 0),
                    Vec::new(),
                );
            }
        }
        // `prepare` succeeded, so a target is bound.
        let target = self.target().expect("DMA port prepared without a target");
        let pa = match self.translate(request, request.len) {
            Ok(pa) => pa,
            Err(status) => return (self.fault_status(request, status, 0), Vec::new()),
        };
        if let Err(status) = self.check_security(&target, pa, request.world) {
            return (self.fault_status(request, status, pa), Vec::new());
        }
        match target.read(pa, len, self.stream(), request.world) {
            Ok(data) => {
                self.reads.fetch_add(1, Ordering::Relaxed);
                self.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                (
                    self.completion(DmaStatus::Ok, data.len() as u64, pa, request.tag),
                    data,
                )
            }
            Err(error) => (
                self.fault_status(request, bus_status(&error), pa),
                Vec::new(),
            ),
        }
    }

    /// Write `data` at `request.iova`.
    pub fn write(&self, request: &DmaRequest, data: &[u8]) -> DmaCompletion {
        if let Err(status) = self.prepare(data.len() as u64) {
            return self.fault_status(request, status, 0);
        }
        if let Some(qos) = &self.qos {
            if let Err(error) = qos.submit(data.len() as u64, 0) {
                return self.fault_status(request, bus_status(&error), 0);
            }
        }
        let target = self.target().expect("DMA port prepared without a target");
        let pa = match self.translate(request, data.len() as u64) {
            Ok(pa) => pa,
            Err(status) => return self.fault_status(request, status, 0),
        };
        if let Err(status) = self.check_security(&target, pa, request.world) {
            return self.fault_status(request, status, pa);
        }
        match target.write(pa, data, self.stream(), request.world) {
            Ok(()) => {
                self.writes.fetch_add(1, Ordering::Relaxed);
                self.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                self.completion(DmaStatus::Ok, data.len() as u64, pa, request.tag)
            }
            Err(error) => self.fault_status(request, bus_status(&error), pa),
        }
    }

    /// Submit a request in its declared direction.
    pub fn submit(&self, request: &DmaRequest, data: &[u8]) -> DmaCompletion {
        match request.direction {
            DmaDirection::Read => self.read(request).0,
            DmaDirection::Write => self.write(request, data),
        }
    }

    fn target(&self) -> Option<Arc<DmaTarget>> {
        self.target.read_or_recover().clone()
    }

    fn prepare(&self, len: u64) -> Result<usize, DmaStatus> {
        if !self.is_enabled() {
            return Err(DmaStatus::Reset);
        }
        if !self.has_target() {
            return Err(DmaStatus::NotReady);
        }
        usize::try_from(len).map_err(|_| DmaStatus::NotSupported)
    }

    fn translate(&self, request: &DmaRequest, len: u64) -> Result<u64, DmaStatus> {
        let Some(translation) = &self.translation else {
            return Ok(request.iova);
        };
        let access = match request.direction {
            DmaDirection::Read => IommuAccess::Read,
            DmaDirection::Write => IommuAccess::Write,
        };
        translation
            .translate(self.stream(), request.iova, len, access)
            .map_err(|error| match error {
                OmniError::AddressNotMapped(_) => DmaStatus::TranslationFault,
                OmniError::PermissionDenied(_) => DmaStatus::PermissionDenied,
                _ => DmaStatus::TargetFault,
            })
    }

    fn check_security(
        &self,
        target: &DmaTarget,
        pa: u64,
        world: SecurityWorld,
    ) -> Result<(), DmaStatus> {
        match target {
            DmaTarget::MemBus(bus) => match bus.check_security(pa, self.stream(), world) {
                Ok(()) => Ok(()),
                Err(error) => Err(bus_status(&error)),
            },
            DmaTarget::HostMemory(_) => Ok(()),
        }
    }

    fn completion(&self, status: DmaStatus, bytes: u64, pa: u64, tag: u64) -> DmaCompletion {
        let mut requester = self.requester.clone();
        requester.stream = self.stream();
        DmaCompletion {
            status,
            bytes,
            pa,
            requester,
            tag,
        }
    }

    fn fault_status(&self, request: &DmaRequest, status: DmaStatus, pa: u64) -> DmaCompletion {
        self.faults.fetch_add(1, Ordering::Relaxed);
        self.completion(status, 0, pa, request.tag)
    }
}

impl DmaTarget {
    fn read(&self, pa: u64, len: usize, stream: u32, world: SecurityWorld) -> OmniResult<Vec<u8>> {
        match self {
            Self::MemBus(bus) => bus.read_bytes(pa, len, stream, world),
            Self::HostMemory(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = pa
                    .checked_add(len as u64)
                    .ok_or(OmniError::AddressNotMapped(pa))?;
                if pa < base || end > base.saturating_add(size) {
                    return Err(OmniError::AddressNotMapped(pa));
                }
                let mut data = vec![0u8; len];
                memory.read_bytes(pa - base, &mut data)?;
                Ok(data)
            }
        }
    }

    fn write(&self, pa: u64, data: &[u8], stream: u32, world: SecurityWorld) -> OmniResult<()> {
        match self {
            Self::MemBus(bus) => bus.write_bytes(pa, data, stream, world),
            Self::HostMemory(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = pa
                    .checked_add(data.len() as u64)
                    .ok_or(OmniError::AddressNotMapped(pa))?;
                if pa < base || end > base.saturating_add(size) {
                    return Err(OmniError::AddressNotMapped(pa));
                }
                memory.write_bytes(pa - base, data)
            }
        }
    }
}

fn bus_status(error: &OmniError) -> DmaStatus {
    match error {
        OmniError::PermissionDenied(_) | OmniError::SecurityViolation(_, _) => {
            DmaStatus::PermissionDenied
        }
        _ => DmaStatus::TargetFault,
    }
}

/// Registry of boundary-owned DMA ports.
#[derive(Default)]
pub struct DmaPortRegistry {
    ports: BTreeMap<String, Arc<DmaPort>>,
}

impl DmaPortRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `port`, replacing any port with the same id.
    pub fn insert(&mut self, port: Arc<DmaPort>) {
        self.ports.insert(port.id().to_string(), port);
    }

    /// Look up a port by id.
    pub fn get(&self, id: &str) -> Option<Arc<DmaPort>> {
        self.ports.get(id).cloned()
    }

    /// Port ids in order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.ports.keys().map(String::as_str)
    }

    /// Number of ports.
    pub fn len(&self) -> usize {
        self.ports.len()
    }

    /// Whether no ports are registered.
    pub fn is_empty(&self) -> bool {
        self.ports.is_empty()
    }
}

fn status_to_fault(status: DmaStatus, iova: u64) -> DmaFault {
    match status {
        DmaStatus::Ok => unreachable!("successful completion mapped as fault"),
        DmaStatus::TranslationFault => DmaFault::Translation(iova),
        DmaStatus::PermissionDenied => DmaFault::Permission,
        DmaStatus::TargetFault => DmaFault::Target,
        DmaStatus::NotReady => DmaFault::NotReady,
        DmaStatus::Reset => DmaFault::Reset,
        DmaStatus::NotSupported => DmaFault::NotSupported,
    }
}

impl DmaPortLookup for DmaPortRegistry {
    fn dma_read(
        &self,
        port: &str,
        iova: u64,
        len: usize,
        world: SecurityWorld,
    ) -> Result<(Vec<u8>, u64), DmaFault> {
        let Some(port) = self.get(port) else {
            return Err(DmaFault::UnknownPort(port.to_string()));
        };
        let request = DmaRequest {
            iova,
            len: len as u64,
            direction: DmaDirection::Read,
            world,
            tag: 0,
        };
        let (completion, data) = port.read(&request);
        match completion.status {
            DmaStatus::Ok => Ok((data, completion.pa)),
            status => Err(status_to_fault(status, iova)),
        }
    }

    fn dma_write(
        &self,
        port: &str,
        iova: u64,
        data: &[u8],
        world: SecurityWorld,
    ) -> Result<u64, DmaFault> {
        let Some(port) = self.get(port) else {
            return Err(DmaFault::UnknownPort(port.to_string()));
        };
        let request = DmaRequest {
            iova,
            len: data.len() as u64,
            direction: DmaDirection::Write,
            world,
            tag: 0,
        };
        let completion = port.write(&request, data);
        match completion.status {
            DmaStatus::Ok => Ok(completion.pa),
            status => Err(status_to_fault(status, iova)),
        }
    }

    fn dma_reset(&self, port: &str) -> Result<(), DmaFault> {
        let Some(port) = self.get(port) else {
            return Err(DmaFault::UnknownPort(port.to_string()));
        };
        port.reset();
        Ok(())
    }

    fn dma_set_stream(&self, port: &str, stream: u32) -> Result<(), DmaFault> {
        let Some(port) = self.get(port) else {
            return Err(DmaFault::UnknownPort(port.to_string()));
        };
        port.set_stream(stream);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::error::OmniResult;
    use rhetsim_core::iommu::{DomainId, IommuPerms};
    use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
    use rhetsim_core::security::MemSecurity;
    use rhetsim_core::unit::UnitId;
    use rhetsim_kit::{BoundarySideId, DmaPortClient, DomainPath};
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
}
