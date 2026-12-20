//! RISC-V PLIC (Platform-Level Interrupt Controller)
//!
//! Memory map (SiFive spec):
//!   0x000000 ..= 0x000FFF  priority[1..=1023]  (4 bytes each, source 0 reserved)
//!   0x001000 ..= 0x00107F  pending[0..=31]      (32 × 4-byte words, bit per source)
//!   0x002000 ..= 0x1F1FFF  enable[ctx][0..=31]  (per-context enable bits, 0x80 stride)
//!   0x200000 ..= 0x3FFFFF  threshold/claim      (per-context, 0x1000 stride)
//!     +0x000  threshold
//!     +0x004  claim/complete
//!
//! Minimum advertised size: 0x400000 (4 MiB); larger context counts grow
//! the threshold/claim region (0x200000 + num_contexts * 0x1000).
//!
//! Default semantics follow the PLIC spec: priority/threshold are 3-bit,
//! pending is a gateway latch, claim clears pending and records the claiming
//! context until complete, completion re-pends a level source that is still
//! asserted, and edge/MSI pulses latch until claim without re-pending after
//! complete. The K230 vendor quirks (`auto_complete_claims`, `local_core_view`)
//! are opt-in `PlicConfig` fields and are off in the default PLIC.

pub mod system_desc;

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc,
};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::regs::{Access, RegSpec, RegisterArray, RegisterMap};
use rhetsim_kit::rhetsim_core::irq::{IrqLineDesc, IrqLineId, IrqLineSource, IrqProvider, IrqSink};
use rhetsim_kit::sync::{MutexExt, RwLockExt};
use rhetsim_kit::system_desc::SystemDescriptionBehavior;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::wake::WakeHook;
use rhetsim_kit::Trace;
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

const MIN_PLIC_SIZE: u64 = 0x40_0000;

/// Address footprint advertised by the PLIC: the standard 4 MiB window,
/// extended when `num_contexts` needs threshold/claim pages past it.
fn plic_size(num_contexts: usize) -> u64 {
    let contexts_end =
        CONTEXT_BASE.saturating_add((num_contexts as u64).saturating_mul(CONTEXT_STRIDE));
    contexts_end.max(MIN_PLIC_SIZE)
}
/// Maximum source ID per RISC-V PLIC spec: source 0 is reserved, so
/// 32 bitmap words cover IDs 1..=1023.
const MAX_SOURCES: usize = 1023;
const MAX_CONTEXTS: usize = 15872; // spec max
const MAX_PRIORITY: u32 = 0x7; // 3-bit priority/threshold field
const PRIORITY_BASE: u64 = 0x0;
pub const PENDING_BASE: u64 = 0x1000;
pub const ENABLE_BASE: u64 = 0x2000;
pub const ENABLE_STRIDE: u64 = 0x80;
pub const CONTEXT_BASE: u64 = 0x20_0000;
pub const CONTEXT_STRIDE: u64 = 0x1000;

/// Source ID 0 is reserved, so source IDs 1..=num_sources occupy
/// `num_sources / 32 + 1` bitmap words. A source ID that is a multiple of 32
/// lives in bit 0 of its word; when `num_sources % 32 == 0` that is one more
/// word than `div_ceil(num_sources, 32)`.
fn bitmap_words(num_sources: usize) -> usize {
    num_sources / 32 + 1
}

/// Valid source bits for one bitmap word (source 0 and IDs beyond
/// `num_sources` are reserved/read-only zero).
fn valid_word_mask(num_sources: usize, word: usize) -> u32 {
    let mut mask = u32::MAX;
    if word == 0 {
        mask &= !1;
    }
    let base = word * 32;
    if base > num_sources {
        return 0;
    }
    let remaining = num_sources - base + 1;
    if remaining < 32 {
        mask &= (1u32 << remaining) - 1;
    }
    mask
}

struct PlicState {
    priority: Vec<u32>,
    pending: Vec<u32>,
    /// Current source line level for level-triggered withdrawals/re-pends.
    level: Vec<bool>,
    enable: Vec<Vec<u32>>,
    threshold: Vec<u32>,
    /// Active claim owner per source (0 = unclaimed, otherwise context + 1).
    owner: Vec<u32>,
}

impl PlicState {
    fn set_pending(&mut self, irq: usize) {
        let word = irq / 32;
        let bit = irq % 32;
        if word < self.pending.len() {
            self.pending[word] |= 1 << bit;
        }
    }

    fn clear_pending(&mut self, irq: usize) {
        let word = irq / 32;
        let bit = irq % 32;
        if word < self.pending.len() {
            self.pending[word] &= !(1 << bit);
        }
    }

    /// Highest-priority pending, enabled, unclaimed source whose priority is
    /// strictly above the context threshold. Ties go to the lowest source ID.
    fn highest_pending(&self, context: usize, num_sources: usize) -> Option<u32> {
        let threshold = self.threshold[context] & MAX_PRIORITY;
        let mut best_irq = None;
        let mut best_prio = 0u32;
        for word in 0..self.pending.len() {
            let mut candidates = self.pending[word] & self.enable[context][word];
            while candidates != 0 {
                let bit = candidates.trailing_zeros();
                candidates &= candidates - 1;
                let irq = (word * 32 + bit as usize) as u32;
                if irq == 0 || irq as usize > num_sources {
                    continue;
                }
                if self.owner[irq as usize] != 0 {
                    continue;
                }
                let prio = self.priority[irq as usize] & MAX_PRIORITY;
                if prio > threshold && prio > best_prio {
                    best_prio = prio;
                    best_irq = Some(irq);
                }
            }
        }
        best_irq
    }
}

pub struct Plic {
    id: UnitId,
    base: u64,
    num_sources: usize,
    num_contexts: usize,
    state: Arc<RwLock<PlicState>>,
    /// K230-style claim: a claim read returns the pending source without
    /// gating further interrupts until a completion write. The vendor
    /// RT-Smart PLIC handler claims in a loop and never writes completion.
    /// Explicit platform config only; off by default (pure PLIC semantics).
    auto_complete_claims: AtomicBool,
    /// K230-style local-core view: each core accesses the local M/S contexts
    /// 0/1; the SoC routes them to that core's context pair. Explicit
    /// platform config only; off by default.
    local_core_view: AtomicBool,
    wake_hook: Arc<Mutex<Option<WakeHook>>>,
    trace: Arc<Mutex<Trace>>,
}

impl Plic {
    /// Fallible constructor used by the component factory and config
    /// validation; invalid source/context counts return `InvalidConfig`.
    pub fn try_new(
        id: &str,
        num_sources: usize,
        num_contexts: usize,
        base: u64,
    ) -> OmniResult<Self> {
        if num_sources == 0 || num_sources > MAX_SOURCES {
            return Err(OmniError::InvalidConfig(format!(
                "PLIC num_sources {num_sources} is outside 1..={MAX_SOURCES}"
            )));
        }
        if num_contexts == 0 || num_contexts > MAX_CONTEXTS {
            return Err(OmniError::InvalidConfig(format!(
                "PLIC num_contexts {num_contexts} is outside 1..={MAX_CONTEXTS}"
            )));
        }
        Ok(Self::build(id, num_sources, num_contexts, base))
    }

    /// Compatibility constructor for direct callers. Invalid counts are
    /// clamped rather than asserted; validated construction goes through
    /// [`Plic::try_new`] and `PlicConfig`.
    pub fn new(id: &str, num_sources: usize, num_contexts: usize, base: u64) -> Self {
        let num_sources = num_sources.clamp(1, MAX_SOURCES);
        let num_contexts = num_contexts.clamp(1, MAX_CONTEXTS);
        Self::build(id, num_sources, num_contexts, base)
    }

    fn build(id: &str, num_sources: usize, num_contexts: usize, base: u64) -> Self {
        let words = bitmap_words(num_sources);
        Self {
            id: UnitId::new(id),
            base,
            num_sources,
            num_contexts,
            state: Arc::new(RwLock::new(PlicState {
                priority: vec![0u32; num_sources + 1],
                pending: vec![0u32; words],
                level: vec![false; num_sources + 1],
                enable: vec![vec![0u32; words]; num_contexts],
                threshold: vec![0u32; num_contexts],
                owner: vec![0u32; num_sources + 1],
            })),
            auto_complete_claims: AtomicBool::new(false),
            local_core_view: AtomicBool::new(false),
            wake_hook: Arc::new(Mutex::new(None)),
            trace: Arc::new(Mutex::new(Trace::new("rhetsim-intc-plic"))),
        }
    }

    /// Retained for the `IrqProvider` contract. PLIC claims are always
    /// exclusive until completion (claim clears pending and records the
    /// owning context), so there is no separate sequential/MTTCG mode.
    pub fn set_smp_claim(&self, _enabled: bool) {}

    /// Model a PLIC that auto-completes a claim: the claim read returns the
    /// pending source but does not block the next claim of the same source
    /// until a completion write. The K230 vendor RT-Smart handler claims in a
    /// loop and never completes, so the level line must keep re-arming.
    pub fn set_auto_complete_claims(&self, enabled: bool) {
        self.auto_complete_claims.store(enabled, Ordering::Relaxed);
    }

    /// Enable the K230 per-core local view: accesses from core `i` to
    /// contexts 0/1 (its local M/S contexts) are routed to the model's
    /// context pair `2*i`/`2*i+1`.
    pub fn set_local_core_view(&self, enabled: bool) {
        self.local_core_view.store(enabled, Ordering::Relaxed);
    }

    /// Install the Component API trace handle.
    pub fn set_trace(&self, trace: Trace) {
        *self.trace.lock_or_recover() = trace;
    }

    fn trace_event(&self, category: &str, message: impl Into<String>) {
        let trace = self.trace.lock_or_recover();
        if trace.enabled() {
            trace.event(category, message.into());
        }
    }

    /// Translate a guest offset for the accessing core's local PLIC view.
    fn local_offset(&self, offset: u64, initiator: u32) -> u64 {
        let shift = 2 * initiator as usize;
        if !self.local_core_view.load(Ordering::Relaxed) || initiator == 0 {
            return offset;
        }
        if (ENABLE_BASE..CONTEXT_BASE).contains(&offset) {
            let rel = offset - ENABLE_BASE;
            let ctx = (rel / ENABLE_STRIDE) as usize;
            if ctx < 2 {
                return ENABLE_BASE + ((ctx + shift) as u64) * ENABLE_STRIDE + rel % ENABLE_STRIDE;
            }
        }
        if offset >= CONTEXT_BASE {
            let rel = offset - CONTEXT_BASE;
            let ctx = (rel / CONTEXT_STRIDE) as usize;
            if ctx < 2 {
                return CONTEXT_BASE
                    + ((ctx + shift) as u64) * CONTEXT_STRIDE
                    + rel % CONTEXT_STRIDE;
            }
        }
        offset
    }

    /// Clear all PLIC state using interior mutability.
    pub fn reset_state(&self) -> OmniResult<()> {
        let mut state = self.state.write_or_recover();
        state.priority.fill(0);
        state.pending.fill(0);
        state.level.fill(false);
        state.threshold.fill(0);
        for v in &mut state.enable {
            v.fill(0);
        }
        state.owner.fill(0);
        Ok(())
    }

    /// Install (or clear) the MTTCG wake hint. Unset in the default runtime.
    pub fn set_wake_hook(&self, hook: Option<WakeHook>) {
        let mut slot = self.wake_hook.lock_or_recover();
        *slot = hook;
    }

    fn notify_wake(&self) {
        let hook = {
            let slot = self.wake_hook.lock_or_recover();
            slot.clone()
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    pub fn pending_irq(&self, context: usize) -> Option<u32> {
        if context >= self.num_contexts {
            return None;
        }
        let state = self.state.read_or_recover();
        state.highest_pending(context, self.num_sources)
    }

    /// Claim under one write lock: return and clear the highest-priority
    /// pending+enabled source and record this context as its owner until a
    /// completion write. The K230 quirk (`auto_complete_claims`) returns the
    /// source without clearing it or requiring completion.
    fn claim(&self, context: usize) -> Option<u32> {
        if context >= self.num_contexts {
            return None;
        }
        let auto_complete = self.auto_complete_claims.load(Ordering::Relaxed);
        let mut state = self.state.write_or_recover();
        let irq = state.highest_pending(context, self.num_sources)?;
        let idx = irq as usize;
        if auto_complete {
            // K230 quirk: a still-asserted level source stays pending for
            // repeated claims without completion. Edge/pulse sources have no
            // line level and must still self-clear on claim.
            if !state.level[idx] {
                state.clear_pending(idx);
            }
        } else {
            state.clear_pending(idx);
            state.owner[idx] = context as u32 + 1;
        }
        Some(irq)
    }
}

impl Unit for Plic {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-intc-plic"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SINK
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        Some(Arc::new(self.sink_handle()))
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.reset_state()
    }
}

impl MemTarget for Plic {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        plic_size(self.num_contexts)
    }

    fn read_from(&self, offset: u64, size: MemAccessSize, initiator: u32) -> OmniResult<u64> {
        self.read(self.local_offset(offset, initiator), size)
    }

    fn write_from(
        &self,
        offset: u64,
        size: MemAccessSize,
        val: u64,
        initiator: u32,
    ) -> OmniResult<()> {
        self.write(self.local_offset(offset, initiator), size, val)
    }

    fn read(&self, offset: u64, _size: MemAccessSize) -> OmniResult<u64> {
        let state = self.state.read_or_recover();

        // Priority registers
        if (PRIORITY_BASE..PENDING_BASE).contains(&offset) {
            let idx = (offset / 4) as usize;
            if idx > 0 && idx <= self.num_sources {
                return Ok((state.priority[idx] & MAX_PRIORITY) as u64);
            }
            return Ok(0);
        }

        // Pending registers (read-only gateway latches)
        if (PENDING_BASE..ENABLE_BASE).contains(&offset) {
            let word = ((offset - PENDING_BASE) / 4) as usize;
            if word < state.pending.len() {
                return Ok((state.pending[word] & valid_word_mask(self.num_sources, word)) as u64);
            }
            return Ok(0);
        }

        // Enable registers
        if (ENABLE_BASE..CONTEXT_BASE).contains(&offset) {
            let rel = offset - ENABLE_BASE;
            let ctx = (rel / ENABLE_STRIDE) as usize;
            let word = ((rel % ENABLE_STRIDE) / 4) as usize;
            if ctx < self.num_contexts && word < state.enable[ctx].len() {
                return Ok(
                    (state.enable[ctx][word] & valid_word_mask(self.num_sources, word)) as u64,
                );
            }
            return Ok(0);
        }

        // Context threshold/claim
        if offset >= CONTEXT_BASE {
            let rel = offset - CONTEXT_BASE;
            let ctx = (rel / CONTEXT_STRIDE) as usize;
            let reg = rel % CONTEXT_STRIDE;
            if ctx < self.num_contexts {
                match reg {
                    0 => return Ok((state.threshold[ctx] & MAX_PRIORITY) as u64),
                    4 => {
                        drop(state);
                        if let Some(irq) = self.claim(ctx) {
                            self.trace_event("plic", format!("claim context={ctx} irq={irq}"));
                            return Ok(irq as u64);
                        }
                        return Ok(0);
                    }
                    _ => {}
                }
            }
        }

        Ok(0)
    }

    fn write(&self, offset: u64, _size: MemAccessSize, val: u64) -> OmniResult<()> {
        let auto_complete = self.auto_complete_claims.load(Ordering::Relaxed);
        let changed = {
            let mut state = self.state.write_or_recover();

            // Priority
            if (PRIORITY_BASE..PENDING_BASE).contains(&offset) {
                let idx = (offset / 4) as usize;
                if idx > 0 && idx <= self.num_sources {
                    state.priority[idx] = val as u32 & MAX_PRIORITY;
                    self.trace_event(
                        "plic",
                        format!("priority source={idx} value={}", state.priority[idx]),
                    );
                    true
                } else {
                    false
                }
            } else if (PENDING_BASE..ENABLE_BASE).contains(&offset) {
                // Pending: read-only (set via gateway/IrqSink, cleared by claim)
                false
            } else if (ENABLE_BASE..CONTEXT_BASE).contains(&offset) {
                // Enable
                let rel = offset - ENABLE_BASE;
                let ctx = (rel / ENABLE_STRIDE) as usize;
                let word = ((rel % ENABLE_STRIDE) / 4) as usize;
                if ctx < self.num_contexts && word < state.enable[ctx].len() {
                    let masked = val as u32 & valid_word_mask(self.num_sources, word);
                    state.enable[ctx][word] = masked;
                    self.trace_event(
                        "plic",
                        format!("enable context={ctx} word={word} value=0x{masked:08X}"),
                    );
                    true
                } else {
                    false
                }
            } else if offset >= CONTEXT_BASE {
                // Context threshold/complete
                let rel = offset - CONTEXT_BASE;
                let ctx = (rel / CONTEXT_STRIDE) as usize;
                let reg = rel % CONTEXT_STRIDE;
                if ctx >= self.num_contexts {
                    false
                } else {
                    match reg {
                        0 => {
                            state.threshold[ctx] = val as u32 & MAX_PRIORITY;
                            self.trace_event(
                                "plic",
                                format!("threshold context={ctx} value={}", state.threshold[ctx]),
                            );
                            true
                        }
                        4 => {
                            // Complete the source claimed by this context. A
                            // level-sensitive source that is still asserted is
                            // re-pended by the gateway after completion.
                            let irq = val as u32;
                            if irq != 0
                                && (irq as usize) <= self.num_sources
                                && !auto_complete
                                && state.owner[irq as usize] == ctx as u32 + 1
                            {
                                let idx = irq as usize;
                                state.owner[idx] = 0;
                                if state.level[idx] {
                                    state.set_pending(idx);
                                }
                                self.trace_event(
                                    "plic",
                                    format!("complete context={ctx} irq={irq}"),
                                );
                                true
                            } else {
                                false
                            }
                        }
                        _ => false,
                    }
                }
            } else {
                false
            }
        };

        if changed {
            self.notify_wake();
        }
        Ok(())
    }
}

impl Plic {
    fn sink_handle(&self) -> PlicSink {
        PlicSink {
            state: Arc::clone(&self.state),
            num_sources: self.num_sources,
            wake_hook: Arc::clone(&self.wake_hook),
            trace: Arc::clone(&self.trace),
        }
    }
}

impl IrqSink for Plic {
    fn raise(&self, irq_num: u32) -> OmniResult<()> {
        self.sink_handle().raise(irq_num)
    }

    fn lower(&self, irq_num: u32) -> OmniResult<()> {
        self.sink_handle().lower(irq_num)
    }

    fn pulse(&self, irq_num: u32) -> OmniResult<()> {
        self.sink_handle().pulse(irq_num)
    }

    fn irq_count(&self) -> u32 {
        self.num_sources as u32
    }
}

/// 与 PLIC 共享状态的 sink 句柄，可由 Realizer 挂到 IRQ 总线上。
struct PlicSink {
    state: Arc<RwLock<PlicState>>,
    num_sources: usize,
    wake_hook: Arc<Mutex<Option<WakeHook>>>,
    trace: Arc<Mutex<Trace>>,
}

impl PlicSink {
    fn trace_event(&self, category: &str, message: impl Into<String>) {
        let trace = self.trace.lock_or_recover();
        if trace.enabled() {
            trace.event(category, message.into());
        }
    }

    fn notify_wake(&self) {
        let hook = {
            let slot = self.wake_hook.lock_or_recover();
            slot.clone()
        };
        if let Some(hook) = hook {
            hook();
        }
    }
}

impl PlicSink {
    fn validate_source(&self, irq_num: u32) -> OmniResult<usize> {
        if irq_num == 0 || irq_num as usize > self.num_sources {
            return Err(OmniError::IrqNotFound(format!(
                "source {} out of range",
                irq_num
            )));
        }
        Ok(irq_num as usize)
    }
}

impl IrqSink for PlicSink {
    fn raise(&self, irq_num: u32) -> OmniResult<()> {
        let idx = self.validate_source(irq_num)?;
        {
            let mut state = self.state.write_or_recover();
            state.level[idx] = true;
            if state.owner[idx] == 0 {
                state.set_pending(idx);
            }
        }
        self.trace_event("plic", format!("raise source={irq_num}"));
        self.notify_wake();
        Ok(())
    }

    fn lower(&self, irq_num: u32) -> OmniResult<()> {
        let idx = self.validate_source(irq_num)?;
        {
            let mut state = self.state.write_or_recover();
            state.level[idx] = false;
            if state.owner[idx] == 0 {
                state.clear_pending(idx);
            }
        }
        self.trace_event("plic", format!("lower source={irq_num}"));
        self.notify_wake();
        Ok(())
    }

    fn pulse(&self, irq_num: u32) -> OmniResult<()> {
        let idx = self.validate_source(irq_num)?;
        {
            let mut state = self.state.write_or_recover();
            // Edge/MSI pulse: latch pending independently of the line level;
            // claim clears it and completion does not re-pend it.
            state.set_pending(idx);
        }
        self.trace_event("plic", format!("pulse source={irq_num}"));
        self.notify_wake();
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        self.num_sources as u32
    }
}

/// 某个 PLIC context 的输出线，可由 RISC-V CPU 轮询同步到 mip.MEIP/SEIP。
pub struct PlicContextLine {
    plic: Arc<Plic>,
    context: usize,
}

impl PlicContextLine {
    pub fn new(plic: Arc<Plic>, context: usize) -> Self {
        Self { plic, context }
    }
}

impl IrqLineSource for PlicContextLine {
    fn is_asserted(&self) -> bool {
        self.plic.pending_irq(self.context).is_some()
    }
}

/// Catalog-built PLIC unit holding a shared `Arc<Plic>`.
///
/// The wrapper lets the Realizer own the unit while architecture boot code
/// takes the concrete PLIC handle for context-line and MTTCG wiring.
pub struct PlicUnit {
    inner: Arc<Plic>,
}

impl PlicUnit {
    /// Wrap a shared PLIC.
    pub fn new(inner: Arc<Plic>) -> Self {
        Self { inner }
    }

    /// Shared PLIC handle.
    pub fn inner(&self) -> Arc<Plic> {
        Arc::clone(&self.inner)
    }
}

impl Unit for PlicUnit {
    fn id(&self) -> &UnitId {
        self.inner.id()
    }

    fn kind(&self) -> &'static str {
        "rhetsim-intc-plic"
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SINK
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self.inner.as_ref() as &dyn MemTarget)
    }

    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        Some(Arc::clone(&self.inner) as Arc<dyn IrqSink>)
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.inner.reset_state()
    }

    fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(Arc::clone(&self.inner) as Arc<dyn Any + Send + Sync>)
    }

    fn as_irq_provider(&self) -> Option<Arc<dyn IrqProvider>> {
        Some(Arc::new(PlicProvider {
            plic: Arc::clone(&self.inner),
        }))
    }
}

/// Per-hart external lines backed by one PLIC (context 2*hart/2*hart+1),
/// exposed through the foundation contract.
struct PlicProvider {
    plic: Arc<Plic>,
}

/// Line ids agreed between the RISC-V core and the PLIC.
const LINE_EXTERNAL: &str = "external";
const LINE_SUPERVISOR_EXTERNAL: &str = "supervisor_external";

impl IrqProvider for PlicProvider {
    fn irq_lines(&self) -> &[IrqLineDesc] {
        use std::sync::OnceLock;
        static LINES_CACHED: OnceLock<Vec<IrqLineDesc>> = OnceLock::new();
        LINES_CACHED.get_or_init(|| {
            vec![
                IrqLineDesc {
                    id: IrqLineId(LINE_EXTERNAL.to_string()),
                },
                IrqLineDesc {
                    id: IrqLineId(LINE_SUPERVISOR_EXTERNAL.to_string()),
                },
            ]
        })
    }

    fn line(&self, hart: u32, id: &IrqLineId) -> Option<Arc<dyn IrqLineSource>> {
        let hart = hart as usize;
        match id.0.as_str() {
            LINE_EXTERNAL => Some(Arc::new(PlicContextLine::new(
                Arc::clone(&self.plic),
                hart * 2,
            ))),
            LINE_SUPERVISOR_EXTERNAL => Some(Arc::new(PlicContextLine::new(
                Arc::clone(&self.plic),
                hart * 2 + 1,
            ))),
            _ => None,
        }
    }

    fn set_smp_claim(&self, enabled: bool) {
        self.plic.set_smp_claim(enabled);
    }

    fn set_wake_hook(&self, hook: Option<crate::WakeHook>) {
        self.plic.set_wake_hook(hook);
    }
}

/// Typed manifest configuration for the PLIC.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_plic_config")]
pub struct PlicConfig {
    /// Number of interrupt sources (IDs 1..=num_sources).
    #[serde(default = "default_sources")]
    pub num_sources: usize,
    /// Number of contexts (usually 2 per hart).
    #[serde(default = "default_contexts")]
    pub num_contexts: usize,
    /// MMIO base address.
    #[serde(default = "default_base")]
    pub base: u64,
    /// K230-style claim without completion writes (platform quirk; default
    /// false gives pure PLIC claim/complete semantics).
    #[serde(default)]
    pub auto_complete_claims: bool,
    /// K230 per-core local M/S context view (platform quirk; default false).
    #[serde(default)]
    pub local_core_view: bool,
}

fn default_sources() -> usize {
    64
}

fn default_contexts() -> usize {
    2
}

fn default_base() -> u64 {
    0x0C00_0000
}

fn validate_plic_config(config: &PlicConfig) -> Result<(), String> {
    if config.num_sources == 0 || config.num_sources > MAX_SOURCES {
        return Err(format!(
            "num_sources {} is outside 1..={MAX_SOURCES}",
            config.num_sources
        ));
    }
    if config.num_contexts == 0 || config.num_contexts > MAX_CONTEXTS {
        return Err(format!(
            "num_contexts {} is outside 1..={MAX_CONTEXTS}",
            config.num_contexts
        ));
    }
    if config.base > u64::MAX - plic_size(config.num_contexts) {
        return Err(format!(
            "base {:#x} overlaps the end of the address space",
            config.base
        ));
    }
    Ok(())
}

fn plic_register_map() -> RegisterMap {
    RegisterMap {
        registers: vec![
            RegSpec::new(0x0000, "PRIORITY", 4, Access::Rw, 0),
            RegSpec::new(0x1000, "PENDING", 4, Access::Ro, 0),
            RegSpec::new(0x2000, "ENABLE", 4, Access::Rw, 0),
            RegSpec::new(0x20_0000, "CONTEXT", 4, Access::Rw, 0),
        ],
        arrays: vec![
            RegisterArray {
                name: "priority",
                base: 0,
                stride: 4,
                count: 64,
                width: 4,
                access: Access::Rw,
                reset: 0,
            },
            RegisterArray {
                name: "pending",
                base: 0x1000,
                stride: 4,
                count: 32,
                width: 4,
                access: Access::Ro,
                reset: 0,
            },
            RegisterArray {
                name: "enable",
                base: 0x2000,
                stride: ENABLE_STRIDE,
                count: 2,
                width: 4,
                access: Access::Rw,
                reset: 0,
            },
            RegisterArray {
                name: "context",
                base: CONTEXT_BASE,
                stride: CONTEXT_STRIDE,
                count: 2,
                width: 4,
                access: Access::Rw,
                reset: 0,
            },
        ],
    }
}

/// Component class metadata and factory for the PLIC.
pub fn plic_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-intc-plic", ComponentCategory::InterruptController)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            ComponentBehavior::new().with_system_description(SystemDescriptionBehavior {
                formats: system_desc::behavior_formats(),
                interrupt_spec: Some(rhetsim_kit::system_desc::InterruptSpecEncoding::Linear),
            }),
        )
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SINK)
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::IrqSink,
            ComponentRole::IrqProvider,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(system_desc::describer)
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("plic", FidelityLevel::Functional)])
        .config::<PlicConfig>()
        .registers(plic_register_map())
        .unit_factory(|ctx| {
            let config = ctx.config::<PlicConfig>()?;
            let plic = Arc::new(Plic::try_new(
                ctx.id.as_str(),
                config.num_sources,
                config.num_contexts,
                config.base,
            )?);
            plic.set_auto_complete_claims(config.auto_complete_claims);
            plic.set_local_core_view(config.local_core_view);
            plic.set_trace(ctx.trace("rhetsim-intc-plic"));
            Ok(Box::new(PlicUnit::new(plic)))
        })
        .build()
}

rhetsim_kit::register_component!(plic_class, PLIC_CLASS_REGISTRATION);
