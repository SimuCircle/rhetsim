//! Pure-performance K230 AI2D device.
//!
//! The device implements the same MMIO/IRQ contract as the functional AI2D
//! but never executes the bilinear resize and never touches guest memory. On
//! each `calc_enable` trigger it decodes the 36-word register window, derives
//! the tile work, turns it into a modeled duration with [`Ai2dTiming`], and
//! queues the tile behind the ones already in flight. The boot loop polls the
//! device; jobs complete serially at their modeled deadlines, and the level
//! IRQ 191 is raised on the batch's unmasked tile (`intr_mask == 0`). The
//! guest therefore sees modeled latency and wakes from its blocking
//! `poll(fd, POLLIN, -1)` exactly as with the functional model.
//!
//! The vendor builder submits a whole batch of tile windows (here fifteen)
//! before its single poll, so a trigger may not be dropped while a tile is
//! in flight: every trigger is a job, and completion advances with modeled
//! time, not with guest polls.
//!
//! Pure performance means the resized output is not written; the AI golden
//! comparison uses the functional device. A configuration the functional
//! decoder rejects fails immediately with `intr_num = 2` and an IRQ (the
//! probe's empty window), without touching the queue.

use crate::prepare::{prepare, Ai2dWorkCounters};
use crate::timing::Ai2dTiming;
use rhetsim_ai2d_k230_model_api::metrics::AI2D_METRICS;
use rhetsim_ai2d_k230_model_api::validate_dma;
use rhetsim_ai2d_k230_model_api::{
    INTR_EXCEPTION, INTR_OK, MMIO_SIZE, REG_CALC_ENABLE_WORD, REG_INTR_CLEAR, REG_INTR_NUM,
};
use rhetsim_kit::backend::timing::{TimingKind, TimingModel};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::bus::timing_coordinator::SharedTimingModel;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::metrics::{sample as sample_metric, MetricDesc, MetricSample, MetricsSource};
use rhetsim_kit::profile::{ProfileHook, ProfileReportRequest};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_kit::Clock;
use rhetsim_kit::Trace;
use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use tracing::warn;

/// Maximum number of tiles queued behind the active tile.
pub const MAX_PENDING_JOBS: usize = 256;

/// Time source for the performance device.
enum DeviceClock {
    /// Shared CLINT tick counter (legacy boot path).
    Ticks(Arc<AtomicU64>),
    /// Nanosecond clock advanced by the platform timing coordinator.
    Ns(Clock),
}

impl DeviceClock {
    fn now_ns(&self, ns_per_tick: u64) -> u64 {
        match self {
            Self::Ticks(counter) => counter.load(Ordering::Relaxed).saturating_mul(ns_per_tick),
            Self::Ns(clock) => clock.now_ns(),
        }
    }

    fn advance_to(&self, now_ns: u64) -> RhetResult<()> {
        if let Self::Ns(clock) = self {
            if now_ns > clock.now_ns() {
                clock.advance_to(now_ns)?;
            }
        }
        Ok(())
    }
}

/// Immutable snapshot of the device's accumulated work and job accounting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerfSnapshot {
    pub work: Ai2dWorkCounters,
    pub jobs: u64,
    pub failed_jobs: u64,
    pub last_duration_ns: u64,
    pub pending: bool,
}

impl PerfSnapshot {
    /// Rebuild a snapshot from the unified metric contract.
    pub fn from_metric_samples(samples: &[MetricSample]) -> Option<Self> {
        let get = |name: &str| sample_metric(samples, name).unwrap_or(0);
        Some(Self {
            work: Ai2dWorkCounters {
                jobs: sample_metric(samples, "jobs")?,
                output_pixels: get("output_pixels"),
                pad_pixels: get("pad_pixels"),
                taps: get("taps"),
                src_bytes: get("src_bytes"),
                dst_bytes: get("dst_bytes"),
                dma_reads: get("dma_reads"),
                dma_writes: get("dma_writes"),
            },
            jobs: sample_metric(samples, "jobs")?,
            failed_jobs: get("failed_jobs"),
            last_duration_ns: get("last_duration_ns"),
            pending: false,
        })
    }
}

/// One tile in the serialized AI2D pipeline.
#[derive(Debug, Clone, Copy)]
struct QueuedJob {
    work: Ai2dWorkCounters,
    duration_ns: u64,
    cmd_id: bool,
    intr_mask: bool,
}

#[derive(Debug, Clone)]
struct PerfState {
    regs: Vec<u8>,
    intr_num: u16,
    irq_raised: bool,
    /// Successfully completed tiles.
    jobs: u64,
    /// Unsupported-configuration triggers.
    failed_jobs: u64,
    /// Accumulated work of completed tiles (`work.jobs == jobs`).
    work: Ai2dWorkCounters,
    /// The tile currently executing, if any.
    active: Option<QueuedJob>,
    /// Tiles submitted after the active one, in trigger order.
    pending: VecDeque<QueuedJob>,
    deadline_tick: Option<u64>,
    last_duration_ns: u64,
}

impl Default for PerfState {
    fn default() -> Self {
        Self {
            regs: vec![0u8; MMIO_SIZE as usize],
            intr_num: INTR_OK,
            irq_raised: false,
            jobs: 0,
            failed_jobs: 0,
            work: Ai2dWorkCounters::default(),
            active: None,
            pending: VecDeque::new(),
            deadline_tick: None,
            last_duration_ns: 0,
        }
    }
}

impl PerfState {
    fn read_u32(&self, offset: u64) -> u32 {
        read_u32(&self.regs, offset)
    }

    fn refresh_intr(&mut self) {
        let start = REG_INTR_NUM as usize;
        if let Some(slot) = self.regs.get_mut(start..start + 2) {
            slot.copy_from_slice(&self.intr_num.to_le_bytes());
        }
    }
}

fn read_u32(regs: &[u8], offset: u64) -> u32 {
    let start = offset as usize;
    let mut value = 0u32;
    for i in 0..4 {
        if let Some(byte) = regs.get(start + i) {
            value |= u32::from(*byte) << (i * 8);
        }
    }
    value
}

fn overlaps(start: usize, end: usize, reg: u64, len: u64) -> bool {
    let reg_start = reg as usize;
    let reg_end = reg_start + len as usize;
    start < reg_end && reg_start < end
}

/// Pure-performance K230 AI2D.
pub struct Ai2dPerf {
    id: UnitId,
    base: u64,
    bus: RwLock<Option<Arc<MemBus>>>,
    initiator: u32,
    world: SecurityWorld,
    state: RwLock<PerfState>,
    irq_line: Option<IrqLine>,
    /// Platform time source.
    clock: DeviceClock,
    /// Nanoseconds per CLINT tick.
    ns_per_tick: u64,
    timing: Ai2dTiming,
    timing_kind: TimingKind,
    trace: Trace,
    /// Completion events raised since the last `take_events`.
    events: AtomicU32,
}

impl Ai2dPerf {
    /// Create a device with an external CLINT-tick clock.
    pub fn new(
        id: &str,
        base: u64,
        timing: Ai2dTiming,
        clock: Arc<AtomicU64>,
        ns_per_tick: u64,
    ) -> Self {
        Self::with_parts(
            id,
            base,
            timing,
            DeviceClock::Ticks(clock),
            ns_per_tick,
            None,
            TimingKind::Loose,
        )
    }

    /// Create a device driven by a platform nanosecond clock.
    pub fn with_clock(
        id: &str,
        base: u64,
        timing: Ai2dTiming,
        clock: Clock,
        ns_per_tick: u64,
        timing_kind: TimingKind,
    ) -> Self {
        Self::with_parts(
            id,
            base,
            timing,
            DeviceClock::Ns(clock),
            ns_per_tick,
            None,
            timing_kind,
        )
    }

    /// Create a device with a pre-attached (unused) DMA bus.
    pub fn with_bus(
        id: &str,
        base: u64,
        timing: Ai2dTiming,
        clock: Arc<AtomicU64>,
        ns_per_tick: u64,
        bus: Arc<MemBus>,
    ) -> Self {
        Self::with_parts(
            id,
            base,
            timing,
            DeviceClock::Ticks(clock),
            ns_per_tick,
            Some(bus),
            TimingKind::Loose,
        )
    }

    fn with_parts(
        id: &str,
        base: u64,
        timing: Ai2dTiming,
        clock: DeviceClock,
        ns_per_tick: u64,
        bus: Option<Arc<MemBus>>,
        timing_kind: TimingKind,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            bus: RwLock::new(bus),
            initiator: 3,
            world: SecurityWorld::Normal,
            state: RwLock::new(PerfState::default()),
            irq_line: None,
            clock,
            ns_per_tick: ns_per_tick.max(1),
            timing,
            timing_kind,
            trace: Trace::new("rhetsim-k230-ai2d"),
            events: AtomicU32::new(0),
        }
    }

    /// Model name for logs and reports.
    pub fn model(&self) -> &'static str {
        "performance"
    }

    pub fn initiator(&self) -> u32 {
        self.initiator
    }

    pub fn set_initiator(&mut self, initiator: u32) {
        self.initiator = initiator;
    }

    pub fn set_bus(&self, bus: Arc<MemBus>) {
        *self.bus.write_or_recover() = Some(bus);
    }

    pub fn attach_irq(&mut self, line: IrqLine) {
        self.irq_line = Some(line);
    }

    /// Install the Component API trace handle.
    pub fn set_trace(&mut self, trace: Trace) {
        self.trace = trace;
    }

    /// Replace the CLINT clock (used when the boot path builds the CLINT).
    pub fn set_clock(&mut self, clock: Arc<AtomicU64>, ns_per_tick: u64) {
        self.clock = DeviceClock::Ticks(clock);
        self.ns_per_tick = ns_per_tick.max(1);
    }

    /// Completed tiles (incremented at modeled completion).
    pub fn jobs(&self) -> u64 {
        self.state.read_or_recover().jobs
    }

    /// Triggers the decoder rejected.
    pub fn failed_jobs(&self) -> u64 {
        self.state.read_or_recover().failed_jobs
    }

    /// Accumulated work of completed tiles.
    pub fn work(&self) -> Ai2dWorkCounters {
        self.state.read_or_recover().work
    }

    pub fn snapshot(&self) -> PerfSnapshot {
        let state = self.state.read_or_recover();
        PerfSnapshot {
            work: state.work,
            jobs: state.jobs,
            failed_jobs: state.failed_jobs,
            last_duration_ns: state.last_duration_ns,
            pending: state.deadline_tick.is_some() || !state.pending.is_empty(),
        }
    }

    /// Absolute tick of the pending modeled deadline.
    pub fn next_event_tick(&self) -> Option<u64> {
        self.state.read_or_recover().deadline_tick
    }

    /// Complete every tile whose modeled deadline has arrived.
    ///
    /// Jobs execute serially: completing one starts the next queued tile at
    /// `previous_deadline + duration`. The level IRQ is raised on the batch's
    /// unmasked tile (`intr_mask == 0`), matching the runtime's batch
    /// submit/one-poll pattern; masked intermediate tiles complete silently.
    /// Returns `true` when the completion interrupt was raised (the caller
    /// should wake parked harts). A `cmd_id` tile also completes without a
    /// CPU interrupt. Safe to call at any time; a completed job is not
    /// completed twice.
    pub fn poll(&self, now_tick: u64) -> bool {
        let mut raised = false;
        let mut lower = false;
        let mut completed_jobs = Vec::new();
        {
            let mut state = self.state.write_or_recover();
            while let Some(deadline) = state.deadline_tick {
                if now_tick < deadline {
                    break;
                }
                let Some(job) = state.active.take() else {
                    state.deadline_tick = None;
                    break;
                };
                state.work.accumulate(&job.work);
                state.jobs = state.jobs.saturating_add(1);
                completed_jobs.push(state.jobs);
                state.last_duration_ns = job.duration_ns;
                if !job.cmd_id && !job.intr_mask {
                    state.intr_num = INTR_OK;
                    state.refresh_intr();
                    state.irq_raised = true;
                    raised = true;
                } else {
                    // Masked intermediate tile or cmd_id: complete silently.
                    state.irq_raised = false;
                    lower = true;
                }
                match state.pending.pop_front() {
                    Some(next) => {
                        let ticks = next.duration_ns.div_ceil(self.ns_per_tick).max(1);
                        state.deadline_tick = Some(deadline.saturating_add(ticks));
                        state.active = Some(next);
                    }
                    None => {
                        state.deadline_tick = None;
                    }
                }
            }
        }
        for jobs in completed_jobs {
            self.trace.event("dma", format!("complete job={jobs}"));
        }
        if raised {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(line) = &self.irq_line {
            if raised {
                let _ = line.raise();
            } else if lower {
                let _ = line.lower();
            }
        }
        raised
    }

    fn fail_job(&self, state: &mut PerfState, reason: &str) {
        state.intr_num = INTR_EXCEPTION;
        state.irq_raised = true;
        state.failed_jobs = state.failed_jobs.saturating_add(1);
        // A rejected trigger is a failed job of its own: leave already queued
        // valid tiles in flight, matching the functional model's synchronous
        // completion of earlier triggers.
        state.refresh_intr();
        warn!(target: "ai2d.perf", reason, "ai2d perf: job rejected");
    }

    fn start_job(&self, state: &mut PerfState) {
        let mut words = [0u32; 36];
        for (index, word) in words.iter_mut().enumerate() {
            *word = state.read_u32(index as u64 * 4);
        }
        let job = match prepare(&words) {
            Ok(job) => job,
            Err(reason) => {
                self.fail_job(state, reason);
                return;
            }
        };
        if let Some(bus) = self.bus.read_or_recover().clone() {
            if let Err(reason) = validate_dma(&words, &bus, self.initiator, self.world) {
                self.fail_job(state, reason);
                return;
            }
        }
        let queued = QueuedJob {
            work: job.work,
            duration_ns: self.timing.account(&job.work).duration_ns,
            cmd_id: job.cmd_id,
            intr_mask: job.intr_mask,
        };
        if state.active.is_none() {
            let ticks = queued.duration_ns.div_ceil(self.ns_per_tick).max(1);
            let now = self.clock.now_ns(self.ns_per_tick) / self.ns_per_tick;
            state.deadline_tick = Some(now.saturating_add(ticks));
            state.active = Some(queued);
        } else {
            if state.pending.len() >= MAX_PENDING_JOBS {
                self.fail_job(state, "pending queue full");
                return;
            }
            state.pending.push_back(queued);
        }
        state.intr_num = INTR_OK;
        state.irq_raised = false;
        state.refresh_intr();
    }
}

impl Unit for Ai2dPerf {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-k230-ai2d"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        self.world = ctx.world;
        if self.bus.read_or_recover().is_none() {
            *self.bus.write_or_recover() = ctx.mem_bus.clone();
        }
        if self.irq_line.is_none() {
            if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
                self.irq_line = Some(line);
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        *self.state.write_or_recover() = PerfState::default();
        self.events.store(0, Ordering::Relaxed);
        if let Some(line) = &self.irq_line {
            let _ = line.lower();
        }
        Ok(())
    }
}

unit_capabilities! {
    Ai2dPerf {
        mem_target: |this| {
            Some(this)
        },
        irq_source_descs: |_this| Some({
            static DESCS: OnceLock<Vec<IrqSourceDesc>> = OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
        timing_model: |this| {
            Some(this)
        },
        metrics_source: |this| {
            Some(this)
        },
        profile_hook: |this| {
            Some(this)
        },
    }
}

impl ProfileHook for Ai2dPerf {
    fn profile_key(&self) -> &'static str {
        "ai2d"
    }

    fn profile_label(&self) -> &'static str {
        "AI2D"
    }

    fn model_name(&self) -> &'static str {
        self.model()
    }

    fn jobs(&self) -> u64 {
        Ai2dPerf::jobs(self)
    }

    fn summary(&self) -> String {
        let snapshot = self.snapshot();
        let work = snapshot.work;
        format!(
            "model={} jobs={} failed_jobs={} output_pixels={} pad_pixels={} taps={} \
             src_bytes={} dst_bytes={} dma_reads={} dma_writes={} last_duration_ns={}",
            self.model(),
            snapshot.jobs,
            snapshot.failed_jobs,
            work.output_pixels,
            work.pad_pixels,
            work.taps,
            work.src_bytes,
            work.dst_bytes,
            work.dma_reads,
            work.dma_writes,
            snapshot.last_duration_ns
        )
    }

    fn supports_report(&self) -> bool {
        true
    }

    fn write_report(&self, request: &ProfileReportRequest<'_>) -> Result<(), String> {
        let config: serde_json::Value = serde_json::from_str(request.config_json)
            .map_err(|error| format!("invalid AI2D config JSON: {error}"))?;
        let snapshot = self.profile_snapshot();
        let inputs = crate::report::Inputs {
            label: request.label,
            config: &config,
            snapshot: &snapshot,
        };
        crate::report::write_report(request.dir, &inputs).map_err(|error| error.to_string())
    }

    fn report_snapshot(&self) -> Option<Box<dyn Any + Send + Sync>> {
        Some(Box::new(self.profile_snapshot()))
    }
}

impl Ai2dPerf {
    fn profile_snapshot(&self) -> PerfSnapshot {
        let mut snapshot = self.snapshot();
        snapshot.pending = self.next_event_tick().is_some();
        snapshot
    }
}

impl MetricsSource for Ai2dPerf {
    fn metric_descs(&self) -> &[MetricDesc] {
        AI2D_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let state = self.state.read_or_recover();
        let work = state.work;
        vec![
            MetricSample {
                name: "jobs",
                value: state.jobs,
            },
            MetricSample {
                name: "failed_jobs",
                value: state.failed_jobs,
            },
            MetricSample {
                name: "output_pixels",
                value: work.output_pixels,
            },
            MetricSample {
                name: "pad_pixels",
                value: work.pad_pixels,
            },
            MetricSample {
                name: "taps",
                value: work.taps,
            },
            MetricSample {
                name: "src_bytes",
                value: work.src_bytes,
            },
            MetricSample {
                name: "dst_bytes",
                value: work.dst_bytes,
            },
            MetricSample {
                name: "dma_reads",
                value: work.dma_reads,
            },
            MetricSample {
                name: "dma_writes",
                value: work.dma_writes,
            },
            MetricSample {
                name: "last_duration_ns",
                value: state.last_duration_ns,
            },
        ]
    }
}

impl SharedTimingModel for Ai2dPerf {
    fn next_event_ns(&self) -> Option<u64> {
        self.next_event_tick()
            .map(|tick| tick.saturating_mul(self.ns_per_tick))
    }

    fn advance_ns(&self, now_ns: u64) -> RhetResult<()> {
        self.clock.advance_to(now_ns)?;
        let now_tick = now_ns / self.ns_per_tick.max(1);
        self.poll(now_tick);
        Ok(())
    }

    fn timing_kind(&self) -> TimingKind {
        self.timing_kind
    }

    fn take_events(&self) -> u32 {
        self.events.swap(0, Ordering::Relaxed)
    }
}

impl TimingModel for Ai2dPerf {
    fn next_event_ns(&self) -> Option<u64> {
        SharedTimingModel::next_event_ns(self)
    }

    fn advance(&mut self, now_ns: u64) -> RhetResult<()> {
        SharedTimingModel::advance_ns(self, now_ns)
    }

    fn timing_kind(&self) -> TimingKind {
        SharedTimingModel::timing_kind(self)
    }

    fn take_events(&mut self) -> u32 {
        SharedTimingModel::take_events(self)
    }
}

impl MemTarget for Ai2dPerf {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        MMIO_SIZE
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let state = self.state.read_or_recover();
        let count = (size as usize).min(8);
        let mut value = 0u64;
        for i in 0..count {
            if let Some(byte) = state.regs.get(offset as usize + i) {
                value |= u64::from(*byte) << (i * 8);
            }
        }
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        let n = (size as usize).min(8);
        let start = offset as usize;
        let end = start + n;
        let raise;
        let lower;
        {
            let mut state = self.state.write_or_recover();
            for i in 0..n {
                if let Some(byte) = state.regs.get_mut(start + i) {
                    *byte = (val >> (i * 8)) as u8;
                }
            }
            if overlaps(start, end, REG_CALC_ENABLE_WORD, 4)
                && state.read_u32(REG_CALC_ENABLE_WORD) & 0x8000_0000 != 0
            {
                // The vendor builder submits a whole batch of tile windows
                // before its single poll, so every trigger is a queued job.
                self.start_job(&mut state);
            }
            if overlaps(start, end, REG_INTR_CLEAR, 4) && state.read_u32(REG_INTR_CLEAR) & 1 != 0 {
                state.irq_raised = false;
                let clear = state.read_u32(REG_INTR_CLEAR) & !1;
                let clear_start = REG_INTR_CLEAR as usize;
                if let Some(slot) = state.regs.get_mut(clear_start..clear_start + 4) {
                    slot.copy_from_slice(&clear.to_le_bytes());
                }
            }
            state.refresh_intr();
            raise = state.irq_raised;
            lower = !raise;
        }
        if let Some(line) = &self.irq_line {
            if raise {
                let _ = line.raise();
            } else if lower {
                let _ = line.lower();
            }
        }
        Ok(())
    }
}
