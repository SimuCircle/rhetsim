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
use rhetsim_core::dma_port::{DmaFault, DmaPortLookup, DMA_CHUNK_BYTES, MAX_DMA_BYTES};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::host::HostMemory;
use rhetsim_core::iommu::IommuAccess;
use rhetsim_core::iommu::TranslationState;
use rhetsim_core::mem::MemAccessKind;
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

struct DmaChunk {
    pa: u64,
    len: usize,
}

/// Boundary-owned DMA port.
pub struct DmaPort {
    id: String,
    requester: DmaRequester,
    /// Effective requester stream/endpoint id; host adapters may rebind it
    /// once a runtime PCI BDF determines the VIOT endpoint id.
    stream: AtomicU32,
    /// Bus initiator id used for target `visible_to` checks. Defaults to the
    /// requester stream and is replaced by the realizer's per-unit id.
    visibility_initiator: AtomicU32,
    translation: Option<Arc<TranslationState>>,
    target: RwLock<Option<Arc<DmaTarget>>>,
    enabled: AtomicBool,
    qos: Option<Arc<TimedQosAdapter>>,
    qos_priority: u8,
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
        let initial_stream = requester.stream;
        let stream = AtomicU32::new(initial_stream);
        Self {
            id: id.into(),
            requester,
            stream,
            visibility_initiator: AtomicU32::new(initial_stream),
            translation,
            target: RwLock::new(None),
            enabled: AtomicBool::new(true),
            qos: None,
            qos_priority: 0,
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

    /// Bus initiator id used for target `visible_to` filtering.
    pub fn visibility_initiator(&self) -> u32 {
        self.visibility_initiator.load(Ordering::Acquire)
    }

    /// Set the bus initiator id used for target `visible_to` filtering.
    pub fn set_visibility_initiator(&self, initiator: u32) {
        self.visibility_initiator
            .store(initiator, Ordering::Release);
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

    /// Set the default QoS priority for transactions that do not override it.
    pub fn with_qos_priority(mut self, priority: u8) -> Self {
        self.qos_priority = priority;
        self
    }

    /// Default QoS priority configured for this port.
    pub fn qos_priority(&self) -> u8 {
        self.qos_priority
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
        // `prepare` succeeded, so a target is bound.
        let target = self.target().expect("DMA port prepared without a target");
        let (first_pa, chunks) = match self.translate_chunks(request, len) {
            Ok(chunks) => chunks,
            Err(status) => return (self.fault_status(request, status, 0), Vec::new()),
        };
        let initiator = self.visibility_initiator();
        let world = request.world;
        for chunk in &chunks {
            if let Err(status) = self.check_security(&target, chunk.pa, world) {
                return (self.fault_status(request, status, first_pa), Vec::new());
            }
            if let Err(error) =
                target.validate(chunk.pa, chunk.len, initiator, world, MemAccessKind::Read)
            {
                return (
                    self.fault_status(request, bus_status(&error), first_pa),
                    Vec::new(),
                );
            }
        }
        let priority = request.priority.unwrap_or(self.qos_priority);
        let result = match &self.qos {
            Some(qos) => qos
                .submit_with(request.len, priority, || {
                    self.read_chunks(&target, &chunks, initiator, world)
                })
                .map(|(_, data)| data),
            None => self.read_chunks(&target, &chunks, initiator, world),
        };
        match result {
            Ok(data) => {
                self.reads.fetch_add(1, Ordering::Relaxed);
                self.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                (
                    self.completion(DmaStatus::Ok, data.len() as u64, first_pa, request.tag),
                    data,
                )
            }
            Err(error) => (
                self.fault_status(request, bus_status(&error), first_pa),
                Vec::new(),
            ),
        }
    }

    /// Write `data` at `request.iova`.
    pub fn write(&self, request: &DmaRequest, data: &[u8]) -> DmaCompletion {
        if request.len != data.len() as u64 {
            return self.fault_status(request, DmaStatus::NotSupported, 0);
        }
        if let Err(status) = self.prepare(request.len) {
            return self.fault_status(request, status, 0);
        }
        let target = self.target().expect("DMA port prepared without a target");
        let (first_pa, chunks) = match self.translate_chunks(request, data.len()) {
            Ok(chunks) => chunks,
            Err(status) => return self.fault_status(request, status, 0),
        };
        let initiator = self.visibility_initiator();
        let world = request.world;
        for chunk in &chunks {
            if let Err(status) = self.check_security(&target, chunk.pa, world) {
                return self.fault_status(request, status, first_pa);
            }
            if let Err(error) =
                target.validate(chunk.pa, chunk.len, initiator, world, MemAccessKind::Write)
            {
                return self.fault_status(request, bus_status(&error), first_pa);
            }
        }
        let priority = request.priority.unwrap_or(self.qos_priority);
        let result = match &self.qos {
            Some(qos) => qos
                .submit_with(request.len, priority, || {
                    self.write_chunks(&target, &chunks, data, initiator, world)
                })
                .map(|(_, ())| ()),
            None => self.write_chunks(&target, &chunks, data, initiator, world),
        };
        match result {
            Ok(()) => {
                self.writes.fetch_add(1, Ordering::Relaxed);
                self.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                self.completion(DmaStatus::Ok, data.len() as u64, first_pa, request.tag)
            }
            Err(error) => self.fault_status(request, bus_status(&error), first_pa),
        }
    }

    fn read_chunks(
        &self,
        target: &DmaTarget,
        chunks: &[DmaChunk],
        stream: u32,
        world: SecurityWorld,
    ) -> RhetResult<Vec<u8>> {
        let total: usize = chunks.iter().map(|chunk| chunk.len).sum();
        let mut data = Vec::with_capacity(total);
        for chunk in chunks {
            let part = target.read(chunk.pa, chunk.len, stream, world)?;
            if part.len() != chunk.len {
                return Err(RhetError::Internal(
                    "DMA chunk read returned a short buffer".into(),
                ));
            }
            data.extend_from_slice(&part);
        }
        Ok(data)
    }

    fn write_chunks(
        &self,
        target: &DmaTarget,
        chunks: &[DmaChunk],
        data: &[u8],
        stream: u32,
        world: SecurityWorld,
    ) -> RhetResult<()> {
        let mut offset = 0usize;
        for chunk in chunks {
            let end = offset + chunk.len;
            target.write(chunk.pa, &data[offset..end], stream, world)?;
            offset = end;
        }
        Ok(())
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
        if len > MAX_DMA_BYTES as u64 {
            return Err(DmaStatus::NotSupported);
        }
        usize::try_from(len).map_err(|_| DmaStatus::NotSupported)
    }

    fn translate_chunks(
        &self,
        request: &DmaRequest,
        len: usize,
    ) -> Result<(u64, Vec<DmaChunk>), DmaStatus> {
        let access = match request.direction {
            DmaDirection::Read => IommuAccess::Read,
            DmaDirection::Write => IommuAccess::Write,
        };
        if len == 0 {
            let pa = self.translate_range(request.iova, 0, access)?;
            return Ok((pa, vec![DmaChunk { pa, len: 0 }]));
        }
        let mut chunks = Vec::with_capacity(len.div_ceil(DMA_CHUNK_BYTES));
        let mut offset = 0usize;
        while offset < len {
            let mut chunk_len = (len - offset).min(DMA_CHUNK_BYTES);
            let iova = request.iova.checked_add(offset as u64).ok_or_else(|| {
                if self.translation.is_some() {
                    DmaStatus::TranslationFault
                } else {
                    DmaStatus::TargetFault
                }
            })?;
            if let Some(translation) = &self.translation {
                // Keep each chunk inside one IOMMU mapping; the 4 KiB page
                // mapping common in guests would otherwise fail a 1 MiB chunk
                // with TranslationFault even though every page is mapped.
                if let Some(mapping_end) = translation.mapping_end(self.stream(), iova, access) {
                    let available = mapping_end
                        .checked_sub(iova)
                        .ok_or(DmaStatus::TranslationFault)?;
                    if available == 0 {
                        return Err(DmaStatus::TranslationFault);
                    }
                    chunk_len = chunk_len.min(usize::try_from(available).unwrap_or(usize::MAX));
                }
            }
            let pa = self.translate_range(iova, chunk_len as u64, access)?;
            chunks.push(DmaChunk { pa, len: chunk_len });
            offset += chunk_len;
        }
        let first_pa = chunks.first().map_or(request.iova, |chunk| chunk.pa);
        Ok((first_pa, chunks))
    }

    fn translate_range(&self, iova: u64, len: u64, access: IommuAccess) -> Result<u64, DmaStatus> {
        let Some(translation) = &self.translation else {
            return iova
                .checked_add(len)
                .map(|_| iova)
                .ok_or(DmaStatus::TargetFault);
        };
        translation
            .translate(self.stream(), iova, len, access)
            .map_err(|error| match error {
                RhetError::AddressNotMapped(_) => DmaStatus::TranslationFault,
                RhetError::PermissionDenied(_) => DmaStatus::PermissionDenied,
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
            DmaTarget::MemBus(bus) => {
                match bus.check_security(pa, self.visibility_initiator(), world) {
                    Ok(()) => Ok(()),
                    Err(error) => Err(bus_status(&error)),
                }
            }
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
    fn validate(
        &self,
        pa: u64,
        len: usize,
        stream: u32,
        world: SecurityWorld,
        kind: MemAccessKind,
    ) -> RhetResult<()> {
        match self {
            Self::MemBus(bus) => bus.validate_bytes(pa, len, kind, stream, world),
            Self::HostMemory(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = pa
                    .checked_add(len as u64)
                    .ok_or(RhetError::AddressNotMapped(pa))?;
                if pa < base || end > base.saturating_add(size) {
                    return Err(RhetError::AddressNotMapped(pa));
                }
                Ok(())
            }
        }
    }

    fn read(&self, pa: u64, len: usize, stream: u32, world: SecurityWorld) -> RhetResult<Vec<u8>> {
        match self {
            Self::MemBus(bus) => bus.read_bytes(pa, len, stream, world),
            Self::HostMemory(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = pa
                    .checked_add(len as u64)
                    .ok_or(RhetError::AddressNotMapped(pa))?;
                if pa < base || end > base.saturating_add(size) {
                    return Err(RhetError::AddressNotMapped(pa));
                }
                let mut data = vec![0u8; len];
                memory.read_bytes(pa - base, &mut data)?;
                Ok(data)
            }
        }
    }

    fn write(&self, pa: u64, data: &[u8], stream: u32, world: SecurityWorld) -> RhetResult<()> {
        match self {
            Self::MemBus(bus) => bus.write_bytes(pa, data, stream, world),
            Self::HostMemory(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = pa
                    .checked_add(data.len() as u64)
                    .ok_or(RhetError::AddressNotMapped(pa))?;
                if pa < base || end > base.saturating_add(size) {
                    return Err(RhetError::AddressNotMapped(pa));
                }
                memory.write_bytes(pa - base, data)
            }
        }
    }
}

fn bus_status(error: &RhetError) -> DmaStatus {
    match error {
        RhetError::PermissionDenied(_) | RhetError::SecurityViolation(_, _) => {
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
            priority: None,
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
            priority: None,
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

    fn has_port(&self, port: &str) -> bool {
        self.ports.contains_key(port)
    }

    fn has_ports(&self) -> bool {
        !self.ports.is_empty()
    }
}
