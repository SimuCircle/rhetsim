//! Functional NPU device state, descriptor queue, DMA transport, and Unit model.

use super::metrics::{descriptor_work, NpuMetrics, NPU_METRICS};
use super::regs::{
    DOORBELL_MAX_MACS, IRQ_DONE, IRQ_ERROR, IRQ_QUEUE_EMPTY, STATUS_BUSY, STATUS_ERROR, STATUS_IDLE,
};
use crate::desc::{completion, opcode, Descriptor, DESCRIPTOR_SIZE};
use crate::timing::NpuTiming;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::{MutexExt, RwLockExt};
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_kit::{
    Clock, DmaClient, DmaPortClient, IrqOutput, MetricDesc, MetricSample, MetricsSource, Trace,
};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

#[derive(Debug, Clone)]
pub(super) struct NpuState {
    pub(super) control: u32,
    pub(super) status: u32,
    pub(super) queue_base: u64,
    pub(super) queue_size: u32,
    pub(super) queue_tail: u32,
    pub(super) queue_head: u32,
    pub(super) irq_status: u32,
    pub(super) irq_enable: u32,
    pub(super) error: u32,
    pub(super) metrics: NpuMetrics,
    pub(super) work_descriptors: u64,
    pub(super) work_macs: u64,
    pub(super) work_bytes: u64,
}

impl Default for NpuState {
    fn default() -> Self {
        Self {
            control: 0,
            status: STATUS_IDLE,
            queue_base: 0,
            queue_size: 64,
            queue_tail: 0,
            queue_head: 0,
            irq_status: 0,
            irq_enable: 0,
            error: 0,
            metrics: NpuMetrics::default(),
            work_descriptors: 0,
            work_macs: 0,
            work_bytes: 0,
        }
    }
}

/// NPU DMA transport: a direct bus client or a boundary-owned DMA port.
#[derive(Clone)]
enum NpuDma {
    Local(DmaClient),
    Port(DmaPortClient),
}

/// Functional NPU model.
pub struct Npu {
    id: UnitId,
    pub(super) base: u64,
    dma: RwLock<Option<NpuDma>>,
    dma_port: Option<String>,
    world: SecurityWorld,
    pub(super) state: RwLock<NpuState>,
    pub(super) irq: IrqOutput,
    clock: Clock,
    trace: Mutex<Trace>,
    timing: Option<NpuTiming>,
}

impl Npu {
    /// Create an NPU at `base`; the DMA bus is injected by `realize`.
    pub fn new(id: &str, base: u64) -> Self {
        Self::with_parts(id, base, None, None)
    }

    /// Create an NPU with an analytical timing model.
    pub fn with_timing(id: &str, base: u64, timing: NpuTiming) -> Self {
        Self::with_parts(id, base, None, Some(timing))
    }

    /// Create an NPU with a pre-attached DMA bus (unit tests).
    pub fn with_bus(id: &str, base: u64, bus: Arc<MemBus>) -> Self {
        Self::with_parts(id, base, Some(bus), None)
    }

    /// Create an NPU with a pre-attached DMA bus and an analytical model.
    pub fn with_bus_and_timing(id: &str, base: u64, bus: Arc<MemBus>, timing: NpuTiming) -> Self {
        Self::with_parts(id, base, Some(bus), Some(timing))
    }

    fn with_parts(
        id: &str,
        base: u64,
        bus: Option<Arc<MemBus>>,
        timing: Option<NpuTiming>,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            dma: RwLock::new(
                bus.map(|bus| NpuDma::Local(DmaClient::new(bus, 0, SecurityWorld::Normal))),
            ),
            world: SecurityWorld::Normal,
            dma_port: None,
            state: RwLock::new(NpuState::default()),
            irq: IrqOutput::default(),
            clock: Clock::manual(),
            trace: Mutex::new(Trace::new("rhetsim-npu-selfdef")),
            timing,
        }
    }

    /// Route DMA through a boundary-owned port instead of the local bus.
    pub fn set_dma_port(&mut self, port: Option<String>) {
        self.dma_port = port;
    }

    /// The configured DMA port id, if any.
    pub fn dma_port(&self) -> Option<&str> {
        self.dma_port.as_deref()
    }

    /// The analytical timing model, if configured.
    pub fn timing(&self) -> Option<NpuTiming> {
        self.timing
    }

    /// Current performance counters.
    pub fn metrics(&self) -> NpuMetrics {
        self.state.read_or_recover().metrics
    }

    /// Attach the DMA bus after the unit has been mapped (boot path).
    pub fn set_bus(&self, bus: Arc<MemBus>) {
        *self.dma.write_or_recover() = Some(NpuDma::Local(DmaClient::new(bus, 0, self.world)));
    }

    /// Attach the completion interrupt line.
    pub fn attach_irq(&mut self, line: IrqLine) {
        self.irq.attach(line);
    }

    /// Install the deterministic clock provided by the platform.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// Current clock handle.
    pub fn clock(&self) -> Clock {
        self.clock.clone()
    }

    /// Install the Component API trace handle.
    pub fn set_trace(&self, trace: Trace) {
        *self.trace.lock_or_recover() = trace;
    }

    pub(super) fn trace_event(&self, category: &str, message: impl Into<String>) {
        let trace = self.trace.lock_or_recover();
        if trace.enabled() {
            trace.event(category, message.into());
        }
    }

    pub(super) fn process_queue(&self) {
        let (enabled, queue_base, queue_size, tail, mut head) = {
            let state = self.state.read_or_recover();
            (
                state.control & 1 != 0,
                state.queue_base,
                state.queue_size,
                state.queue_tail,
                state.queue_head,
            )
        };
        if !enabled {
            return;
        }
        if queue_size == 0
            || !queue_size.is_power_of_two()
            || !(16..=256).contains(&queue_size)
            || queue_base % DESCRIPTOR_SIZE as u64 != 0
        {
            self.finish_with_error(completion::QUEUE_ERROR);
            return;
        }

        let pending = tail.wrapping_sub(head);
        if u64::from(pending) > u64::from(queue_size) {
            self.finish_with_error(completion::QUEUE_ERROR);
            return;
        }
        if pending == 0 {
            let asserted = {
                let mut state = self.state.write_or_recover();
                state.irq_status |= IRQ_QUEUE_EMPTY;
                state.irq_status & state.irq_enable != 0
            };
            let _ = self.irq.set(asserted);
            return;
        }

        let asserted = {
            let mut state = self.state.write_or_recover();
            state.status = STATUS_BUSY;
            state.error = 0;
            state.irq_status = 0;
            state.irq_status & state.irq_enable != 0
        };
        let _ = self.irq.set(asserted);

        let mut error = None;
        let mut mac_budget = DOORBELL_MAX_MACS;
        for queued in 0..pending {
            let index = head % queue_size;
            let Some(desc_addr) = queue_base.checked_add(u64::from(index) * DESCRIPTOR_SIZE as u64)
            else {
                if error.is_none() {
                    error = Some(completion::BAD_ADDRESS);
                }
                head = head.wrapping_add(1);
                continue;
            };
            let Some(status_addr) = desc_addr.checked_add(0x3C) else {
                if error.is_none() {
                    error = Some(completion::BAD_ADDRESS);
                }
                head = head.wrapping_add(1);
                continue;
            };
            let mut bytes = [0u8; DESCRIPTOR_SIZE];
            match self.read_bytes(desc_addr, DESCRIPTOR_SIZE as u64) {
                Ok(data) => bytes.copy_from_slice(&data),
                Err(code) => {
                    if error.is_none() {
                        error = Some(code);
                    }
                    head = head.wrapping_add(1);
                    continue;
                }
            }

            let descriptor = Descriptor::decode(&bytes).unwrap_or_default();
            let status = self.execute(&descriptor, &mut mac_budget);
            if status == completion::DONE {
                self.record_metrics(&descriptor, queued);
                self.trace_event("dma", format!("complete descriptor={index}"));
            } else if error.is_none() {
                error = Some(status);
            }
            if let Err(code) = self.write_u32(status_addr, status) {
                if error.is_none() {
                    error = Some(code);
                }
            }
            head = head.wrapping_add(1);
        }

        let asserted = {
            let mut state = self.state.write_or_recover();
            state.queue_head = head;
            if let Some(code) = error {
                state.error = code;
                state.status = STATUS_ERROR;
                state.irq_status |= IRQ_ERROR;
            } else {
                state.status = STATUS_IDLE;
            }
            state.irq_status |= IRQ_DONE;
            state.irq_status & state.irq_enable != 0
        };
        let _ = self.irq.set(asserted);
    }

    fn finish_with_error(&self, code: u32) {
        let asserted = {
            let mut state = self.state.write_or_recover();
            state.error = code;
            state.status = STATUS_ERROR;
            state.irq_status |= IRQ_ERROR;
            state.irq_status & state.irq_enable != 0
        };
        let _ = self.irq.set(asserted);
    }

    /// Account one completed compute descriptor in the timing model.
    ///
    /// Only successfully completed GEMM/softmax descriptors count: NOP/SYNC
    /// carry no modeled work and failed descriptors did not execute. Work
    /// counts (descriptors/MACs/bytes) are always accumulated so functional
    /// and timed models expose the same invariant metrics; only the
    /// nanosecond totals depend on the timing model.
    fn record_metrics(&self, descriptor: &Descriptor, queued: u32) {
        if let Some((macs, bytes)) = descriptor_work(descriptor) {
            let mut state = self.state.write_or_recover();
            state.work_descriptors = state.work_descriptors.saturating_add(1);
            state.work_macs = state.work_macs.saturating_add(macs);
            state.work_bytes = state.work_bytes.saturating_add(bytes);
        }
        let Some(timing) = self.timing else {
            return;
        };
        let breakdown = match descriptor.opcode {
            opcode::GEMM_INT8 => {
                timing.gemm_queued(descriptor.m, descriptor.n, descriptor.k, queued)
            }
            opcode::SOFTMAX => timing.softmax_queued(descriptor.n, queued),
            _ => return,
        };
        let mut state = self.state.write_or_recover();
        state.metrics.last = breakdown;
        state.metrics.total_compute_ns = state
            .metrics
            .total_compute_ns
            .saturating_add(breakdown.compute_ns);
        state.metrics.total_memory_ns = state
            .metrics
            .total_memory_ns
            .saturating_add(breakdown.memory_ns);
        state.metrics.total_duration_ns = state
            .metrics
            .total_duration_ns
            .saturating_add(breakdown.duration_ns);
        state.metrics.total_macs = state.metrics.total_macs.saturating_add(breakdown.macs);
        state.metrics.total_bytes = state.metrics.total_bytes.saturating_add(breakdown.bytes);
        state.metrics.descriptors = state.metrics.descriptors.saturating_add(1);
    }

    pub(super) fn read_bytes(&self, addr: u64, len: u64) -> Result<Vec<u8>, u32> {
        let dma = self.dma.read_or_recover().clone();
        let Some(dma) = dma else {
            return Err(completion::DEVICE_ERROR);
        };
        let Ok(len) = usize::try_from(len) else {
            return Err(completion::OUT_OF_RANGE);
        };
        match dma {
            NpuDma::Local(client) => client
                .read_bytes(addr, len)
                .map_err(|_| completion::BAD_ADDRESS),
            NpuDma::Port(client) => client
                .read_bytes(addr, len, SecurityWorld::Normal)
                .map_err(|_| completion::BAD_ADDRESS),
        }
    }

    pub(super) fn write_u32(&self, addr: u64, value: u32) -> Result<(), u32> {
        let dma = self.dma.read_or_recover().clone();
        let Some(dma) = dma else {
            return Err(completion::DEVICE_ERROR);
        };
        match dma {
            NpuDma::Local(client) => client
                .write_u32(addr, value)
                .map_err(|_| completion::BAD_ADDRESS),
            NpuDma::Port(client) => client
                .write_u32(addr, value, SecurityWorld::Normal)
                .map_err(|_| completion::BAD_ADDRESS),
        }
    }
}

impl Unit for Npu {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-npu-selfdef"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        self.world = ctx.world;
        if self.dma.read_or_recover().is_none() {
            let transport = match self.dma_port.as_deref() {
                Some(port) => {
                    let client = DmaPortClient::from_ctx(ctx, port).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "NPU '{}' declares dma_port '{}' but realize context exposes no DMA ports boundary",
                            self.id, port
                        ))
                    })?;
                    Some(NpuDma::Port(client))
                }
                None => DmaClient::from_ctx(ctx, ctx.initiator_id).map(NpuDma::Local),
            };
            *self.dma.write_or_recover() = transport;
        }
        if let Some(irq) = IrqOutput::resolve(ctx.irq_router, self.id(), "irq") {
            self.irq = irq;
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        let queue_size = self.state.read_or_recover().queue_size;
        *self.state.write_or_recover() = NpuState {
            queue_size,
            ..NpuState::default()
        };
        let _ = self.irq.lower();
        Ok(())
    }
}

unit_capabilities! {
    Npu {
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
        metrics_source: |this| {
            Some(this)
        },
    }
}

impl MetricsSource for Npu {
    fn metric_descs(&self) -> &[MetricDesc] {
        NPU_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let state = self.state.read_or_recover();
        vec![
            MetricSample {
                name: "descriptors",
                value: state.work_descriptors,
            },
            MetricSample {
                name: "total_macs",
                value: state.work_macs,
            },
            MetricSample {
                name: "total_bytes",
                value: state.work_bytes,
            },
            MetricSample {
                name: "total_compute_ns",
                value: state.metrics.total_compute_ns,
            },
            MetricSample {
                name: "total_memory_ns",
                value: state.metrics.total_memory_ns,
            },
            MetricSample {
                name: "total_duration_ns",
                value: state.metrics.total_duration_ns,
            },
        ]
    }
}
