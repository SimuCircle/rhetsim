//! DRAM memory component — Vec<u8> backed, implements Unit + MemTarget.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::backend::transaction::{
    Completion, CompletionQueue, Request, RequestOp, TransactionEngine, TransactionId,
};
use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ConfidenceLevel, ModelDesc,
    ModelEvidence, ModelGuarantees,
};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{
    access_mask, apply_atomic_op, validate_access_size, AtomicOp, DirectMemory, MemAccessSize,
    MemTarget, MemoryTiming,
};
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitId};
use std::cell::UnsafeCell;
use std::sync::{Arc, RwLock};

/// Decode a scalar through a raw pointer without forming Rust references to
/// the backing allocation.
///
/// # Safety
/// `off + size` must be within the allocation behind `ptr`.
unsafe fn decode_ptr(ptr: *const u8, off: usize, size: MemAccessSize) -> u64 {
    match size {
        MemAccessSize::U8 => unsafe { *ptr.add(off) as u64 },
        MemAccessSize::U16 => unsafe { ptr.add(off).cast::<u16>().read_unaligned() as u64 },
        MemAccessSize::U32 => unsafe { ptr.add(off).cast::<u32>().read_unaligned() as u64 },
        MemAccessSize::U64 => unsafe { ptr.add(off).cast::<u64>().read_unaligned() },
        MemAccessSize::U128 => unreachable!("128-bit access rejected before decode"),
    }
}

/// Encode a scalar through a raw pointer without forming Rust references to
/// the backing allocation.
///
/// # Safety
/// `off + size` must be within the allocation behind `ptr`.
unsafe fn encode_ptr(ptr: *mut u8, off: usize, size: MemAccessSize, val: u64) {
    match size {
        MemAccessSize::U8 => unsafe { *ptr.add(off) = val as u8 },
        MemAccessSize::U16 => unsafe { ptr.add(off).cast::<u16>().write_unaligned(val as u16) },
        MemAccessSize::U32 => unsafe { ptr.add(off).cast::<u32>().write_unaligned(val as u32) },
        MemAccessSize::U64 => unsafe { ptr.add(off).cast::<u64>().write_unaligned(val) },
        MemAccessSize::U128 => unreachable!("128-bit access rejected before encode"),
    }
}

/// Stable backing allocation for DRAM.
///
/// The `Vec` owns the heap allocation, but once constructed the allocation is
/// never resized or exposed through `&mut Vec` / `&mut [u8]` again. All
/// accesses go through the stored raw pointer under the `Dram` access lock so
/// a pointer handed to the JIT fast-TLB path stays valid for the lifetime of
/// the `Dram`.
struct DramStorage {
    ptr: *mut u8,
    len: usize,
    _buffer: UnsafeCell<Vec<u8>>,
}

// SAFETY: `ptr` addresses the fixed, never-resized allocation owned by
// `_buffer` for the lifetime of this value; `Dram` serializes every access
// through its `RwLock`.
unsafe impl Send for DramStorage {}
unsafe impl Sync for DramStorage {}

impl DramStorage {
    fn new(size: usize) -> Self {
        let mut buffer = vec![0u8; size];
        let ptr = buffer.as_mut_ptr();
        let len = buffer.len();
        Self {
            ptr,
            len,
            _buffer: UnsafeCell::new(buffer),
        }
    }

    fn range(&self, offset: u64, len: usize) -> Option<usize> {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len)?;
        (end <= self.len).then_some(start)
    }
}

struct DramInner {
    base: u64,
    data: DramStorage,
    /// Synchronizes host/DMA accesses to the raw backing pointer.
    access: RwLock<()>,
}

impl DramInner {
    fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            data: DramStorage::new(size),
            access: RwLock::new(()),
        }
    }

    fn size(&self) -> u64 {
        self.data.len as u64
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        (self.data.ptr, self.base, self.data.len as u64)
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        let _guard = self.access.read_or_recover();
        let start = self
            .data
            .range(offset, out.len())
            .ok_or(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ))?;
        // SAFETY: `start..start+len` was bounds-checked against the fixed
        // allocation and the lock keeps other host accesses out.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data.ptr.add(start), out.as_mut_ptr(), out.len());
        }
        Ok(())
    }

    fn write_bytes(&self, offset: u64, bytes: &[u8]) -> RhetResult<()> {
        let _guard = self.access.write_or_recover();
        let start = self
            .data
            .range(offset, bytes.len())
            .ok_or(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ))?;
        // SAFETY: `start..start+len` was bounds-checked against the fixed
        // allocation and the write lock keeps other host accesses out.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.ptr.add(start), bytes.len());
        }
        Ok(())
    }

    fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        let (ptr, base, size) = self.host_info();
        if ptr.is_null() || !(ptr as usize).is_multiple_of(8) {
            return None;
        }
        // SAFETY: the Vec buffer is stable for the Dram's lifetime (it is never
        // resized). The engine/CPU callers keep this handle only for
        // single-hart scopes that own the backing exclusively; multi-hart and
        // shared-monitor scopes clear it and stay on the locked MemBus path.
        Some(unsafe { DirectMemory::new(ptr, base, size) })
    }

    fn reset(&self) {
        let _guard = self.access.write_or_recover();
        // SAFETY: the pointer owns `len` zero-initializable bytes and the
        // write lock excludes concurrent host accesses.
        unsafe {
            std::ptr::write_bytes(self.data.ptr, 0, self.data.len);
        }
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        let _guard = self.access.read_or_recover();
        let off = self
            .data
            .range(offset, size as usize)
            .ok_or(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ))?;
        // SAFETY: the range was bounds-checked against the fixed allocation.
        Ok(unsafe { decode_ptr(self.data.ptr, off, size) })
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        validate_access_size(size)?;
        let _guard = self.access.write_or_recover();
        let off = self
            .data
            .range(offset, size as usize)
            .ok_or(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ))?;
        // SAFETY: the range was bounds-checked and the write lock is held.
        unsafe { encode_ptr(self.data.ptr, off, size, val) };
        Ok(())
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        validate_access_size(size)?;
        let _guard = self.access.write_or_recover();
        let off = self
            .data
            .range(offset, size as usize)
            .ok_or(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ))?;
        // SAFETY: the range was bounds-checked and the write lock is held.
        unsafe {
            let old = decode_ptr(self.data.ptr, off, size);
            encode_ptr(
                self.data.ptr,
                off,
                size,
                apply_atomic_op(old, src, size, op),
            );
            Ok(old)
        }
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        validate_access_size(size)?;
        let _guard = self.access.write_or_recover();
        let off = self
            .data
            .range(offset, size as usize)
            .ok_or(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ))?;
        // SAFETY: the range was bounds-checked and the write lock is held.
        unsafe {
            let old = decode_ptr(self.data.ptr, off, size);
            if old == (expected & access_mask(size)) {
                encode_ptr(self.data.ptr, off, size, new);
            }
            Ok(old)
        }
    }
}

/// Host-side view over a DRAM unit's storage.
struct DramHost {
    inner: Arc<DramInner>,
}

impl rhetsim_kit::host::HostMemory for DramHost {
    fn base(&self) -> u64 {
        self.inner.base
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.inner.read_bytes(offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.inner.write_bytes(offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        self.inner.host_info()
    }

    fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        self.inner.enable_mttcg_raw()
    }
}

pub struct Dram {
    id: UnitId,
    inner: Arc<DramInner>,
    /// Optional analytical timing parameters (L1/L2 modeling).
    timing: Option<MemoryTiming>,
    host: Arc<dyn rhetsim_kit::host::HostMemory>,
}

impl Dram {
    fn from_inner(id: &str, inner: Arc<DramInner>, timing: Option<MemoryTiming>) -> Self {
        let host = Arc::new(DramHost {
            inner: Arc::clone(&inner),
        });
        Self {
            id: UnitId::new(id),
            inner,
            timing,
            host,
        }
    }

    pub fn new(id: &str, size: usize) -> Self {
        Self::with_base(id, size, 0)
    }

    pub fn with_base(id: &str, size: usize, base: u64) -> Self {
        Self::from_inner(id, Arc::new(DramInner::new(base, size)), None)
    }

    /// Create a DRAM with analytical timing parameters.
    ///
    /// The parameters are an accounting declaration only; guest reads and
    /// writes still take the functional `MemTarget` path. `service_ns` and
    /// `DramTransaction` expose the modeled delay separately.
    pub fn with_timing(id: &str, size: usize, base: u64, timing: MemoryTiming) -> Self {
        Self::from_inner(id, Arc::new(DramInner::new(base, size)), Some(timing))
    }

    /// The configured timing parameters, if any.
    pub fn timing(&self) -> Option<MemoryTiming> {
        self.timing
    }

    /// Modeled service time for a burst, if timing is configured.
    ///
    /// Accounting/diagnostic helper; the `MemTarget` access path does not add
    /// this delay to simulation time.
    pub fn service_ns(&self, bytes: u64, queued: u32) -> Option<u64> {
        self.timing.map(|timing| timing.service_ns(bytes, queued))
    }

    pub fn host_info(&self) -> (*mut u8, u64, u64) {
        self.inner.host_info()
    }

    /// Copy `out.len()` bytes starting at guest physical `offset`.
    pub fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.inner.read_bytes(offset, out)
    }

    /// Write bytes starting at guest physical `offset`.
    pub fn write_bytes(&self, offset: u64, bytes: &[u8]) -> RhetResult<()> {
        self.inner.write_bytes(offset, bytes)
    }

    pub fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        self.inner.enable_mttcg_raw()
    }
}

impl Unit for Dram {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-mem-dram"
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.inner.reset();
        Ok(())
    }
}

unit_capabilities! {
    Dram {
        mem_target: |this| {
            Some(this)
        },
        host_memory: |this| {
            Some(this.host.clone())
        },
    }
}

impl MemTarget for Dram {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.inner.base
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        self.inner.read(offset, size)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        self.inner.write(offset, size, val)
    }

    fn atomic_load(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        self.inner.read(offset, size)
    }

    fn direct_memory(&self) -> Option<DirectMemory> {
        self.inner.enable_mttcg_raw()
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        self.inner.atomic_rmw(offset, size, op, src)
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        self.inner.atomic_cas(offset, size, expected, new)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        self.inner.read_bytes(offset, buf)
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        self.inner.write_bytes(offset, buf)
    }
}

/// Opt-in transaction adapter that attaches analytical DRAM timing to a memory target.
///
/// This adapter is not wired into the Realizer `MemBus` path; callers that
/// submit transactions to it observe the modeled service time in the
/// completion separately from the byte count. The default guest access path
/// remains functional.
pub struct DramTransaction {
    target: Arc<dyn MemTarget>,
    timing: MemoryTiming,
    queue: CompletionQueue,
}

impl DramTransaction {
    /// Create a timing adapter over `target`.
    pub fn new(target: Arc<dyn MemTarget>, timing: MemoryTiming) -> Self {
        Self {
            target,
            timing,
            queue: CompletionQueue::new(),
        }
    }

    fn offset_of(&self, addr: u64, bytes: u64) -> RhetResult<u64> {
        let base = self.target.base();
        let offset = addr
            .checked_sub(base)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        let end = offset
            .checked_add(bytes)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        if end > self.target.size() {
            return Err(RhetError::AddressNotMapped(addr));
        }
        Ok(offset)
    }

    fn execute(&self, id: TransactionId, request: Request) -> RhetResult<Completion> {
        match request.op {
            RequestOp::MemRead {
                addr,
                size,
                initiator: _,
                world: _,
            } => {
                let offset = self.offset_of(addr, size as u64)?;
                let value = self.target.read(offset, size)?;
                let bytes = size as u64;
                let queued = self.queue.pending() as u32;
                let duration = self.timing.service_ns(bytes, queued);
                Ok(Completion::ok(id, request, duration, bytes, value))
            }
            RequestOp::MemWrite {
                addr,
                size,
                value,
                initiator: _,
                world: _,
            } => {
                let offset = self.offset_of(addr, size as u64)?;
                self.target.write(offset, size, value)?;
                let bytes = size as u64;
                let queued = self.queue.pending() as u32;
                let duration = self.timing.service_ns(bytes, queued);
                Ok(Completion::ok(id, request, duration, bytes, 0))
            }
            _ => Err(RhetError::NotSupported("dram transaction op")),
        }
    }
}

impl TransactionEngine for DramTransaction {
    fn submit(&self, request: Request) -> RhetResult<Completion> {
        self.queue
            .complete_now(request, |id, request| self.execute(id, request))
    }

    fn submit_async(&self, request: Request) -> RhetResult<TransactionId> {
        self.queue
            .queue_now(request, |id, request| self.execute(id, request))
    }

    fn poll_completion(&self) -> Option<Completion> {
        self.queue.pop()
    }

    fn pending(&self) -> usize {
        self.queue.pending()
    }
}

impl rhetsim_kit::host::HostMemory for Dram {
    fn base(&self) -> u64 {
        self.inner.base
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        Dram::read_bytes(self, offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        Dram::write_bytes(self, offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        Dram::host_info(self)
    }

    fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        Dram::enable_mttcg_raw(self)
    }
}

/// Typed manifest configuration for DRAM.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct DramConfig {
    /// Size in bytes.
    #[serde(default)]
    pub size: Option<u64>,
    /// Size in MiB; used when `size` is absent.
    #[serde(default)]
    pub size_mb: Option<u64>,
    /// Guest physical base address.
    #[serde(default)]
    pub base: Option<u64>,
    /// Analytical latency in nanoseconds.
    #[serde(default)]
    pub latency_ns: Option<u64>,
    /// Analytical bandwidth in GB/s.
    #[serde(default)]
    pub bandwidth_gbps: Option<u64>,
    /// Analytical queue depth.
    #[serde(default)]
    pub queue_depth: Option<u32>,
}

fn dram_evidence() -> ModelEvidence {
    ModelEvidence::analytical(
        "DRAM/memory accounting declaration only (not wired into the MemBus access path): latency per queue-depth wave plus transfer time at the configured bandwidth; default parameters are architectural assumptions, not measured DRAM calibration",
    )
    .reference(
        "foundation/rhetsim-core/src/mem.rs (MemoryTiming) and components/memory/rhetsim-mem-dram/src/lib.rs",
    )
    .confidence(ConfidenceLevel::Low, None)
}

/// Component class metadata and memory factory for DRAM.
pub fn dram_class() -> Result<ComponentClass, ComponentError> {
    const TIMED: &[FidelityLevel] = &[
        FidelityLevel::Functional,
        FidelityLevel::Analytical,
        FidelityLevel::Loose,
        FidelityLevel::Approximate,
    ];
    ComponentClass::builder("rhetsim-mem-dram", ComponentCategory::Memory)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
        .unit_caps::<Dram>()
        .roles(&[ComponentRole::Memory, ComponentRole::MainMemory])
        .fidelities(TIMED)
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional)
                .guarantees(ModelGuarantees::FUNCTIONAL),
            ModelDesc::new("analytical", FidelityLevel::Analytical)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .evidence(dram_evidence()),
            ModelDesc::new("loose", FidelityLevel::Loose)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .evidence(dram_evidence()),
            ModelDesc::new("approximate", FidelityLevel::Approximate)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .evidence(dram_evidence()),
        ])
        .config::<DramConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<DramConfig>()?;
            let size_bytes = match config.size {
                Some(size) => size,
                None => config
                    .size_mb
                    .unwrap_or(64)
                    .checked_mul(1024 * 1024)
                    .ok_or_else(|| {
                        RhetError::InvalidConfig("DRAM size_mb overflows bytes".to_string())
                    })?,
            };
            rhetsim_kit::behavior::validate_memory_size(size_bytes)
                .map_err(RhetError::InvalidConfig)?;
            let size = usize::try_from(size_bytes).map_err(|_| {
                RhetError::InvalidConfig(format!("DRAM size {size_bytes} does not fit host usize"))
            })?;
            let base = config.base.unwrap_or(0);
            Ok(Box::new(if ctx.fidelity != FidelityLevel::Functional {
                let timing = MemoryTiming::new(
                    config.latency_ns.unwrap_or(80),
                    config.bandwidth_gbps.unwrap_or(25),
                    config.queue_depth.unwrap_or(16),
                );
                Dram::with_timing(ctx.id.as_str(), size, base, timing)
            } else {
                Dram::with_base(ctx.id.as_str(), size, base)
            }))
        })
        .build()
}

rhetsim_kit::register_component!(dram_class, DRAM_CLASS_REGISTRATION);
