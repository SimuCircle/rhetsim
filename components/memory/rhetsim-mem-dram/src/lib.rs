//! DRAM memory component — Vec<u8> backed, implements Unit + MemTarget.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::backend::transaction::{
    Completion, CompletionQueue, Request, RequestOp, TransactionEngine, TransactionId,
};
use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
use rhetsim_kit::class::{
    BuiltMemory, ComponentCategory, ComponentClass, ComponentError, ComponentRole, ConfidenceLevel,
    ModelDesc, ModelEvidence, ModelGuarantees,
};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::{
    access_mask, apply_atomic_op, validate_access_size, AtomicOp, DirectMemory, MemAccessSize,
    MemTarget, MemoryTiming,
};
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{Unit, UnitCaps, UnitId};
use std::sync::{Arc, RwLock};

fn decode(data: &[u8], off: usize, size: MemAccessSize) -> u64 {
    match size {
        MemAccessSize::U8 => data[off] as u64,
        MemAccessSize::U16 => {
            let mut buf = [0u8; 2];
            buf.copy_from_slice(&data[off..off + 2]);
            u16::from_le_bytes(buf) as u64
        }
        MemAccessSize::U32 => {
            let mut buf = [0u8; 4];
            buf.copy_from_slice(&data[off..off + 4]);
            u32::from_le_bytes(buf) as u64
        }
        MemAccessSize::U64 => {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[off..off + 8]);
            u64::from_le_bytes(buf)
        }
        MemAccessSize::U128 => unreachable!("128-bit access rejected before decode"),
    }
}

fn encode(data: &mut [u8], off: usize, size: MemAccessSize, val: u64) {
    match size {
        MemAccessSize::U8 => data[off] = val as u8,
        MemAccessSize::U16 => data[off..off + 2].copy_from_slice(&(val as u16).to_le_bytes()),
        MemAccessSize::U32 => data[off..off + 4].copy_from_slice(&(val as u32).to_le_bytes()),
        MemAccessSize::U64 => data[off..off + 8].copy_from_slice(&val.to_le_bytes()),
        MemAccessSize::U128 => unreachable!("128-bit access rejected before encode"),
    }
}

pub struct Dram {
    id: UnitId,
    base: u64,
    data: RwLock<Vec<u8>>,
    /// Optional analytical timing parameters (L1/L2 modeling).
    timing: Option<MemoryTiming>,
}

impl Dram {
    pub fn new(id: &str, size: usize) -> Self {
        Self {
            id: UnitId::new(id),
            base: 0,
            data: RwLock::new(vec![0u8; size]),
            timing: None,
        }
    }

    pub fn with_base(id: &str, size: usize, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            data: RwLock::new(vec![0u8; size]),
            timing: None,
        }
    }

    /// Create a DRAM with analytical timing parameters.
    pub fn with_timing(id: &str, size: usize, base: u64, timing: MemoryTiming) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            data: RwLock::new(vec![0u8; size]),
            timing: Some(timing),
        }
    }

    /// The configured timing parameters, if any.
    pub fn timing(&self) -> Option<MemoryTiming> {
        self.timing
    }

    /// Modeled service time for a burst, if timing is configured.
    pub fn service_ns(&self, bytes: u64, queued: u32) -> Option<u64> {
        self.timing.map(|timing| timing.service_ns(bytes, queued))
    }

    pub fn host_info(&self) -> (*mut u8, u64, u64) {
        let data = self.data.read_or_recover();
        (data.as_ptr() as *mut u8, self.base, data.len() as u64)
    }

    /// Copy `out.len()` bytes starting at guest physical `offset`.
    pub fn read_bytes(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        let data = self.data.read_or_recover();
        let start = usize::try_from(offset)
            .ok()
            .filter(|start| {
                start
                    .checked_add(out.len())
                    .is_some_and(|end| end <= data.len())
            })
            .ok_or(OmniError::AddressNotMapped(self.base + offset))?;
        out.copy_from_slice(&data[start..start + out.len()]);
        Ok(())
    }

    /// Write bytes starting at guest physical `offset`.
    pub fn write_bytes(&self, offset: u64, bytes: &[u8]) -> OmniResult<()> {
        let mut data = self.data.write_or_recover();
        let start = usize::try_from(offset)
            .ok()
            .filter(|start| {
                start
                    .checked_add(bytes.len())
                    .is_some_and(|end| end <= data.len())
            })
            .ok_or(OmniError::AddressNotMapped(self.base + offset))?;
        data[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    /// Return a stable direct-memory handle for the single-thread JIT fast
    /// TLB, or `None` if the backing buffer is not 8-byte aligned. DRAM
    /// accesses themselves always use the synchronized locked path; MTTCG
    /// clears the CPU-side handle so concurrent harts never touch raw memory.
    pub fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        let (ptr, base, size) = self.host_info();
        if ptr.is_null() || !(ptr as usize).is_multiple_of(8) {
            return None;
        }
        // SAFETY: the Vec buffer is stable for the Dram's lifetime (it is never
        // resized). Raw MTTCG accesses are disabled; this handle is only kept
        // for API compatibility and single-thread callers that clear it on
        // entering MTTCG.
        Some(unsafe { DirectMemory::new(ptr, base, size) })
    }
}

impl Unit for Dram {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-mem-dram"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::SNAPSHOTTABLE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn reset(&mut self) -> OmniResult<()> {
        let mut data = self.data.write_or_recover();
        data.fill(0);
        Ok(())
    }
}

impl MemTarget for Dram {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.data.read_or_recover().len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        validate_access_size(size)?;
        let data = self.data.read_or_recover();
        let off = offset as usize;
        let nbytes = size as usize;
        if off + nbytes > data.len() {
            return Err(OmniError::AddressNotMapped(self.base + offset));
        }
        Ok(decode(&data, off, size))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        validate_access_size(size)?;
        let mut data = self.data.write_or_recover();
        let off = offset as usize;
        let nbytes = size as usize;
        if off + nbytes > data.len() {
            return Err(OmniError::AddressNotMapped(self.base + offset));
        }
        encode(&mut data, off, size, val);
        Ok(())
    }

    fn atomic_load(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        validate_access_size(size)?;
        self.read(offset, size)
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> OmniResult<u64> {
        validate_access_size(size)?;
        let mut data = self.data.write_or_recover();
        let off = offset as usize;
        let nbytes = size as usize;
        if off + nbytes > data.len() {
            return Err(OmniError::AddressNotMapped(self.base + offset));
        }
        let old = decode(&data, off, size);
        encode(&mut data, off, size, apply_atomic_op(old, src, size, op));
        Ok(old)
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> OmniResult<u64> {
        validate_access_size(size)?;
        let mut data = self.data.write_or_recover();
        let off = offset as usize;
        let nbytes = size as usize;
        if off + nbytes > data.len() {
            return Err(OmniError::AddressNotMapped(self.base + offset));
        }
        let old = decode(&data, off, size);
        if old == (expected & access_mask(size)) {
            encode(&mut data, off, size, new);
        }
        Ok(old)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> OmniResult<()> {
        let data = self.data.read_or_recover();
        let off = offset as usize;
        if off + buf.len() > data.len() {
            return Err(OmniError::AddressNotMapped(self.base + offset));
        }
        buf.copy_from_slice(&data[off..off + buf.len()]);
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> OmniResult<()> {
        let mut data = self.data.write_or_recover();
        let off = offset as usize;
        if off + buf.len() > data.len() {
            return Err(OmniError::AddressNotMapped(self.base + offset));
        }
        data[off..off + buf.len()].copy_from_slice(buf);
        Ok(())
    }
}

/// Transaction adapter that attaches analytical DRAM timing to a memory target.
///
/// Functional data still moves through the target's fast path; the completion
/// carries the modeled service time separately from the byte count.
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

    fn offset_of(&self, addr: u64) -> OmniResult<u64> {
        let base = self.target.base();
        if addr < base {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(addr - base)
    }

    fn execute(&self, id: TransactionId, request: Request) -> OmniResult<Completion> {
        match request.op {
            RequestOp::MemRead {
                addr,
                size,
                initiator: _,
                world: _,
            } => {
                let offset = self.offset_of(addr)?;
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
                let offset = self.offset_of(addr)?;
                self.target.write(offset, size, value)?;
                let bytes = size as u64;
                let queued = self.queue.pending() as u32;
                let duration = self.timing.service_ns(bytes, queued);
                Ok(Completion::ok(id, request, duration, bytes, 0))
            }
            _ => Err(OmniError::NotSupported("dram transaction op")),
        }
    }
}

impl TransactionEngine for DramTransaction {
    fn submit(&self, request: Request) -> OmniResult<Completion> {
        self.queue
            .complete_now(request, |id, request| self.execute(id, request))
    }

    fn submit_async(&self, request: Request) -> OmniResult<TransactionId> {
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
        self.base
    }

    fn size(&self) -> u64 {
        MemTarget::size(self)
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        Dram::read_bytes(self, offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> OmniResult<()> {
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
        "DRAM/memory resource accounting: latency per queue-depth wave plus transfer time at the configured bandwidth; default parameters are architectural assumptions, not measured DRAM calibration",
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
        .caps(UnitCaps::ADDRESSABLE)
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
        .memory_factory(|ctx| {
            let config = ctx.config::<DramConfig>()?;
            let size = config
                .size
                .unwrap_or_else(|| config.size_mb.unwrap_or(64) * 1024 * 1024)
                as usize;
            let base = config.base.unwrap_or(0);
            let dram = if ctx.fidelity != FidelityLevel::Functional {
                let timing = MemoryTiming::new(
                    config.latency_ns.unwrap_or(80),
                    config.bandwidth_gbps.unwrap_or(25),
                    config.queue_depth.unwrap_or(16),
                );
                Arc::new(Dram::with_timing(ctx.id.as_str(), size, base, timing))
            } else {
                Arc::new(Dram::with_base(ctx.id.as_str(), size, base))
            };
            let target: Arc<dyn MemTarget> = dram.clone();
            let host: Arc<dyn rhetsim_kit::host::HostMemory> = dram;
            Ok(BuiltMemory {
                target,
                host: Some(host),
            })
        })
        .build()
}

rhetsim_kit::register_component!(dram_class, DRAM_CLASS_REGISTRATION);
