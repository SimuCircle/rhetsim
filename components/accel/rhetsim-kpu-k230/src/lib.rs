//! K230 KPU ("gnne") functional model.
//!
//! K3.0 models the runtime-visible register contract: the 64-bit control
//! write-mask, the idle/reset status handshake, the timeout shadow and a
//! level-sensitive completion IRQ. Jobs complete immediately.
//!
//! K3.1 adds the instruction layer: [`isa`] holds the full GNNE encoding
//! table and decoder extracted from the nncase K230 compiler, and [`interpreter`]
//! interprets the instruction set (scalar/control, L2 transfers, MFU, and
//! the DM/PU/ACT0/PDP0 compute pipeline).  Enabling the unit through the
//! control register runs the patched program between the start/end PCs,
//! after mirroring the CPU-visible L2 tensor-table window into internal
//! bank 0, and completes the status/IRQ handshake.
//!
//! The vendor kernel driver is only an IRQ/poll shim. The nncase K230 runtime
//! maps the register file through `/dev/mem` and drives it directly, so the
//! model exposes plain MMIO at `0x8040_0000` with the register file starting
//! at `0xF0`.

use rhetsim_kit::sync::RwLockExt;
pub mod class;
pub use rhetsim_kpu_k230_model_api::isa;
pub mod interpreter;

pub use class::kpu_class;
use rhetsim_kpu_k230_model_api::analyze::{analyze, KpuJobTrace};
use rhetsim_kpu_k230_model_api::report::{self, ReportSource};
pub use rhetsim_kpu_k230_model_api::{
    KpuConfig, CTRL_CPU_INTR_CLEAR, CTRL_DEBUG_MODE, CTRL_ENABLE, DEFAULT_STEP_BUDGET, KIND,
    KPU_METRICS, L2_WINDOW_BASE, L2_WINDOW_LEN, MAX_PROGRAM_BYTES, MAX_STEP_BUDGET, MMIO_SIZE,
    REG_AI2D_PC, REG_BREAKPOINT_PC, REG_CLK_GATE, REG_CTRL, REG_END_PC, REG_ICACHE_CFG,
    REG_START_PC, REG_STATUS, REG_TIME_OUT, STATUS_INTR, STATUS_RESET_SHIFT, STATUS_WORK_SHIFT,
    WORK_ERROR, WORK_IDLE, WORK_PENDING, WORK_RUNNING,
};

use crate::interpreter::{Interpreter, Stop, L2_BANKS, L2_BANK_SIZE};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::diag::trace;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::metrics::{MetricDesc, MetricSample, MetricsSource};
use rhetsim_kit::profile::{ProfileHook, ProfileReportRequest};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::Trace;
use std::any::Any;
use std::sync::{Arc, OnceLock, RwLock};

/// Upper bound on retained job traces for the production step oracle.
const MAX_RETAINED_TRACES: usize = 4096;
/// Upper bound on retained trace bytes (program snapshots + tensor tables).
const MAX_RETAINED_TRACE_BYTES: usize = 64 << 20;

#[derive(Debug, Clone)]
struct KpuState {
    /// Byte image of the register file (reads are served from here).
    regs: Vec<u8>,
    /// Decoded control value (write-mask already applied).
    ctrl: u32,
    /// Enable latch.
    enabled: bool,
    work_status: u64,
    exception: u64,
    reset_status: u64,
    intr_status: bool,
    intr_num: u32,
    jobs: u64,
    /// Enable attempts rejected by a fault, bad PC range or step limit.
    failed_jobs: u64,
    /// Sum of the executed instruction counts of successfully completed jobs
    /// (the functional oracle for cross-model step checks).
    steps: u64,
    last_start_pc: u32,
    last_end_pc: u32,
    /// Internal L2 banks, created on the first job and preserved across
    /// jobs like the real KPU's work memory. Reset clears them.
    l2: Option<Vec<Vec<u8>>>,
    /// Completed-job traces for the production replay oracle.
    traces: Vec<KpuJobTrace>,
    /// Bytes retained by `traces`.
    trace_bytes: usize,
    /// A trace could not be retained within the bounds above.
    trace_overflow: bool,
}

impl Default for KpuState {
    fn default() -> Self {
        let mut state = Self {
            regs: vec![0u8; MMIO_SIZE as usize],
            ctrl: 0,
            enabled: false,
            work_status: WORK_IDLE,
            exception: 0,
            reset_status: 0,
            intr_status: false,
            intr_num: 0,
            jobs: 0,
            failed_jobs: 0,
            steps: 0,
            last_start_pc: 0,
            last_end_pc: 0,
            l2: None,
            traces: Vec::new(),
            trace_bytes: 0,
            trace_overflow: false,
        };
        state.refresh_status();
        state
    }
}

impl KpuState {
    fn read_u32(&self, offset: u64) -> u32 {
        read_u32(&self.regs, offset)
    }

    /// Rebuild status words 0/1 in the register image.
    fn refresh_status(&mut self) {
        let low = (self.work_status << STATUS_WORK_SHIFT)
            | (self.exception << 22)
            | (self.reset_status << STATUS_RESET_SHIFT)
            | (u64::from(self.intr_status) << 31)
            | (u64::from(self.intr_num) << 32);
        write_u64(&mut self.regs, REG_STATUS, low);
        write_u64(&mut self.regs, REG_STATUS + 8, 0);
    }

    fn complete_job(&mut self) {
        self.work_status = WORK_IDLE;
        self.exception = 0;
        self.reset_status = 0;
        self.intr_status = true;
        self.intr_num = 0;
        self.jobs = self.jobs.saturating_add(1);
        self.refresh_status();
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

fn write_u64(regs: &mut [u8], offset: u64, value: u64) {
    let start = offset as usize;
    for i in 0..8 {
        if let Some(byte) = regs.get_mut(start + i) {
            *byte = (value >> (i * 8)) as u8;
        }
    }
}

fn overlaps(start: usize, end: usize, reg: u64, len: u64) -> bool {
    let reg_start = reg as usize;
    let reg_end = reg_start + len as usize;
    start < reg_end && reg_start < end
}

/// Functional K230 KPU model.
pub struct Kpu {
    id: UnitId,
    base: u64,
    bus: RwLock<Option<Arc<MemBus>>>,
    initiator: u32,
    world: SecurityWorld,
    state: RwLock<KpuState>,
    irq_line: Option<IrqLine>,
    trace: Trace,
}

impl Kpu {
    /// Create a KPU at `base`; the DMA bus is injected by `realize`.
    pub fn new(id: &str, base: u64) -> Self {
        Self::with_parts(id, base, None)
    }

    /// Create a KPU with a pre-attached DMA bus (unit tests).
    pub fn with_bus(id: &str, base: u64, bus: Arc<MemBus>) -> Self {
        Self::with_parts(id, base, Some(bus))
    }

    fn with_parts(id: &str, base: u64, bus: Option<Arc<MemBus>>) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            bus: RwLock::new(bus),
            initiator: 2,
            world: SecurityWorld::Normal,
            state: RwLock::new(KpuState::default()),
            irq_line: None,
            trace: Trace::new("rhetsim-kpu-k230"),
        }
    }

    /// Bus initiator id used for DMA (hart 0/1 keep 0/1).
    pub fn initiator(&self) -> u32 {
        self.initiator
    }

    /// Set the bus initiator id (boot path / manifest).
    pub fn set_initiator(&mut self, initiator: u32) {
        self.initiator = initiator;
    }

    /// Attach the DMA bus after the platform bus is built.
    pub fn set_bus(&self, bus: Arc<MemBus>) {
        *self.bus.write_or_recover() = Some(bus);
    }

    /// Attach the completion interrupt line.
    pub fn attach_irq(&mut self, line: IrqLine) {
        self.irq_line = Some(line);
    }

    /// Install the Component API trace handle.
    pub fn set_trace(&mut self, trace: Trace) {
        self.trace = trace;
    }

    /// Completed job count (probe/benchmark observability).
    pub fn jobs(&self) -> u64 {
        self.state.read_or_recover().jobs
    }

    /// Enable attempts rejected by a fault, bad PC range or step limit.
    pub fn failed_jobs(&self) -> u64 {
        self.state.read_or_recover().failed_jobs
    }

    /// Sum of the executed instruction counts of successfully completed jobs.
    pub fn kpu_steps(&self) -> u64 {
        self.state.read_or_recover().steps
    }

    /// Program counter range of the last enabled job.
    pub fn last_pc_range(&self) -> (u32, u32) {
        let state = self.state.read_or_recover();
        (state.last_start_pc, state.last_end_pc)
    }

    /// Job traces recorded for completed jobs (production replay oracle).
    pub fn job_traces(&self) -> Vec<KpuJobTrace> {
        self.state.read_or_recover().traces.clone()
    }

    /// Whether a completed job trace was dropped because the retention bounds
    /// were exceeded.
    pub fn trace_overflowed(&self) -> bool {
        self.state.read_or_recover().trace_overflow
    }

    fn record_trace(state: &mut KpuState, trace: KpuJobTrace) {
        let bytes = trace.program.len().saturating_add(trace.tensor_table.len());
        if state.traces.len() >= MAX_RETAINED_TRACES
            || state.trace_bytes.saturating_add(bytes) > MAX_RETAINED_TRACE_BYTES
        {
            state.trace_overflow = true;
            return;
        }
        state.trace_bytes = state.trace_bytes.saturating_add(bytes);
        state.traces.push(trace);
    }

    /// Execute the enabled job with the interpreter and update the status
    /// handshake.  Faults and step-limit exhaustion set the error status and
    /// still raise the interrupt so the runtime never hangs.
    fn run_job(&self, state: &mut KpuState) {
        let bus = self.bus.read_or_recover().clone();
        let Some(bus) = bus else {
            Self::fail_job(state, "no DMA bus");
            tracing::warn!(target: trace::MMIO, unit = "kpu", "kpu: no DMA bus");
            return;
        };
        let start = state.last_start_pc;
        let end = state.last_end_pc;
        if end < start {
            Self::fail_job(state, "end PC below start PC");
            tracing::warn!(target: trace::MMIO, unit = "kpu", "kpu: end PC below start");
            return;
        }
        let len = u64::from(end - start) + 4;
        if len > MAX_PROGRAM_BYTES {
            Self::fail_job(state, "program snapshot too large");
            tracing::warn!(target: trace::MMIO, unit = "kpu", "kpu: program too large");
            return;
        }
        let program =
            match bus.read_bytes(u64::from(start), len as usize, self.initiator, self.world) {
                Ok(program) => program,
                Err(_) => {
                    Self::fail_job(state, "program snapshot read failed");
                    return;
                }
            };
        let table = match bus.read_bytes(L2_WINDOW_BASE, L2_WINDOW_LEN, self.initiator, self.world)
        {
            Ok(table) => table,
            Err(_) => {
                Self::fail_job(state, "tensor table read failed");
                return;
            }
        };
        // The KPU's internal L2 is device memory: carry it across jobs.
        let l2 = state
            .l2
            .take()
            .unwrap_or_else(|| (0..L2_BANKS).map(|_| vec![0u8; L2_BANK_SIZE]).collect());
        let mut interpreter = Interpreter::with_l2_storage(&bus, self.initiator, self.world, l2);
        // Mirror the CPU-visible L2 window into internal bank 0 before the
        // program reads the tensor address table.
        if interpreter.l2_write(0, &table).is_err() {
            state.l2 = Some(interpreter.into_l2());
            Self::fail_job(state, "tensor table mirror failed");
            return;
        }
        let timeout = u64::from(state.read_u32(REG_TIME_OUT));
        let budget = if timeout == 0 {
            DEFAULT_STEP_BUDGET
        } else {
            timeout.saturating_mul(1000).min(MAX_STEP_BUDGET)
        };
        let outcome = interpreter.run(start, end, budget);
        state.l2 = Some(interpreter.into_l2());
        let trace = |steps| KpuJobTrace {
            start_pc: start,
            end_pc: end,
            functional_steps: steps,
            program: program.clone(),
            tensor_table: table.clone(),
        };
        match outcome {
            Ok(Stop::End { steps, .. }) | Ok(Stop::Interrupt { steps, .. }) => {
                state.steps = state.steps.saturating_add(steps);
                tracing::trace!(
                    target: trace::MMIO,
                    unit = "kpu",
                    steps,
                    "kpu: complete"
                );
                Self::record_trace(state, trace(steps));
                state.complete_job();
            }
            Ok(Stop::PcOutOfRange { pc, steps }) if pc > end => {
                // The runtime's end PC may cut the program before its END.
                state.steps = state.steps.saturating_add(steps);
                Self::record_trace(state, trace(steps));
                state.complete_job();
            }
            Ok(Stop::PcOutOfRange { pc, .. }) => {
                Self::fail_job(state, "pc below start");
                tracing::warn!(target: trace::MMIO, unit = "kpu", pc, "kpu: pc fault");
            }
            Ok(Stop::StepLimit { pc, steps }) => {
                Self::fail_job(state, "step limit");
                tracing::warn!(
                    target: trace::MMIO,
                    unit = "kpu",
                    pc,
                    steps,
                    "kpu: step limit"
                );
            }
            Err(fault) => {
                Self::fail_job(state, "instruction fault");
                tracing::warn!(target: trace::MMIO, unit = "kpu", %fault, "kpu: fault");
            }
        }
    }

    fn fail_job(state: &mut KpuState, reason: &str) {
        state.work_status = WORK_ERROR;
        state.exception = 1;
        state.intr_status = true;
        state.intr_num = 0;
        state.failed_jobs = state.failed_jobs.saturating_add(1);
        state.refresh_status();
        tracing::warn!(target: trace::MMIO, unit = "kpu", reason, "kpu: error");
    }

    fn handle_ctrl_write(&self, state: &mut KpuState, end: usize) {
        let value = state.read_u32(REG_CTRL);
        // A 32-bit store at 0x128 carries the value with an implicit all-ones
        // mask; 0x12C carries the write mask; a 64-bit store carries both.
        let mask = if end <= REG_CTRL as usize + 4 {
            0xFFFF_FFFF
        } else {
            state.read_u32(REG_CTRL + 4)
        };
        state.ctrl = (state.ctrl & !mask) | (value & mask);

        let now_enabled = state.ctrl & CTRL_ENABLE != 0;
        if now_enabled && !state.enabled {
            state.enabled = true;
            state.last_start_pc = state.read_u32(REG_START_PC);
            state.last_end_pc = state.read_u32(REG_END_PC);
            tracing::trace!(
                target: trace::MMIO,
                unit = "kpu",
                start_pc = state.last_start_pc,
                end_pc = state.last_end_pc,
                "kpu: enable"
            );
            // Run the patched program from the runtime-provided range.
            let jobs_before = state.jobs;
            self.run_job(state);
            if state.jobs > jobs_before {
                self.trace
                    .event("dma", format!("complete job={}", state.jobs));
            }
        } else if !now_enabled && state.enabled {
            state.enabled = false;
            state.work_status = WORK_IDLE;
            state.reset_status = 0;
            state.refresh_status();
        }

        if state.ctrl & CTRL_CPU_INTR_CLEAR != 0 {
            state.intr_status = false;
            state.intr_num = 0;
            state.ctrl &= !CTRL_CPU_INTR_CLEAR;
            state.refresh_status();
        }
        // Keep the control image coherent with the decoded latch.
        write_u64(
            &mut state.regs,
            REG_CTRL,
            u64::from(state.ctrl) | (u64::from(mask) << 32),
        );
    }
}

impl Unit for Kpu {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-kpu-k230"
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn irq_source_descs(&self) -> &[IrqSourceDesc] {
        static DESCS: OnceLock<Vec<IrqSourceDesc>> = OnceLock::new();
        DESCS.get_or_init(|| {
            vec![IrqSourceDesc {
                name: "irq".to_string(),
                kind: IrqKind::LevelSensitive,
            }]
        })
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        if self.bus.read_or_recover().is_none() {
            *self.bus.write_or_recover() = ctx.mem_bus.clone();
        }
        self.world = ctx.world;
        if self.irq_line.is_none() {
            if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
                self.irq_line = Some(line);
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        *self.state.write_or_recover() = KpuState::default();
        if let Some(line) = &self.irq_line {
            let _ = line.lower();
        }
        Ok(())
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self)
    }

    fn profile_hook(&self) -> Option<&dyn ProfileHook> {
        Some(self)
    }
}

impl ProfileHook for Kpu {
    fn profile_key(&self) -> &'static str {
        "kpu"
    }

    fn profile_label(&self) -> &'static str {
        "KPU"
    }

    fn model_name(&self) -> &'static str {
        "functional"
    }

    fn jobs(&self) -> u64 {
        Kpu::jobs(self)
    }

    fn summary(&self) -> String {
        format!(
            "model=functional jobs={} failed_jobs={} kpu_steps={} last_duration_ns=0",
            Kpu::jobs(self),
            self.failed_jobs(),
            self.kpu_steps()
        )
    }

    fn supports_report(&self) -> bool {
        true
    }

    fn write_report(&self, request: &ProfileReportRequest<'_>) -> Result<(), String> {
        let config: serde_json::Value = serde_json::from_str(request.config_json)
            .map_err(|error| format!("invalid KPU config JSON: {error}"))?;
        let (traces, overflow, failed_jobs, jobs) = {
            let state = self.state.read_or_recover();
            (
                state.traces.clone(),
                state.trace_overflow,
                state.failed_jobs,
                state.jobs,
            )
        };
        if overflow {
            return Err(
                "KPU job trace retention overflowed; the report would be incomplete".to_string(),
            );
        }
        if traces.len() as u64 != jobs {
            return Err(format!(
                "KPU job trace count {} does not match completed jobs {jobs}",
                traces.len()
            ));
        }
        let analysis =
            analyze(&traces).map_err(|error| format!("KPU trace cross-check failed: {error}"))?;
        let inputs = report::Inputs {
            label: request.label,
            config: &config,
            analysis: &analysis,
            source: ReportSource::Functional,
            failed_jobs,
        };
        report::write_report(std::path::Path::new(request.dir), &inputs)
            .map_err(|error| error.to_string())
    }

    fn report_snapshot(&self) -> Option<Box<dyn Any + Send + Sync>> {
        None
    }
}

impl MetricsSource for Kpu {
    fn metric_descs(&self) -> &[MetricDesc] {
        KPU_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let state = self.state.read_or_recover();
        // The functional interpreter executes instructions but does not derive
        // the replay work breakdown; expose the full shared metric contract with
        // the executed step count for `instructions` and zero for unmodeled
        // work-class counters.
        let steps = state.steps;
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
                name: "kpu_steps",
                value: steps,
            },
            MetricSample {
                name: "last_duration_ns",
                value: 0,
            },
            MetricSample {
                name: "instructions",
                value: steps,
            },
            MetricSample {
                name: "scalar_steps",
                value: 0,
            },
            MetricSample {
                name: "control_steps",
                value: 0,
            },
            MetricSample {
                name: "l2_steps",
                value: 0,
            },
            MetricSample {
                name: "conv_steps",
                value: 0,
            },
            MetricSample {
                name: "mfu_steps",
                value: 0,
            },
            MetricSample {
                name: "pdp_steps",
                value: 0,
            },
            MetricSample {
                name: "macs",
                value: 0,
            },
            MetricSample {
                name: "mfu_elements",
                value: 0,
            },
            MetricSample {
                name: "pdp_elements",
                value: 0,
            },
            MetricSample {
                name: "act0_elements",
                value: 0,
            },
            MetricSample {
                name: "l2_read_bytes",
                value: 0,
            },
            MetricSample {
                name: "l2_write_bytes",
                value: 0,
            },
            MetricSample {
                name: "ddr_read_bytes",
                value: 0,
            },
            MetricSample {
                name: "ddr_write_bytes",
                value: 0,
            },
            MetricSample {
                name: "fetch_bytes",
                value: 0,
            },
        ]
    }
}

impl MemTarget for Kpu {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        MMIO_SIZE
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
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

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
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
            if overlaps(start, end, REG_CTRL, 8) {
                self.handle_ctrl_write(&mut state, end);
            }
            raise = state.intr_status;
            lower = !raise;
            // Status fields are synthesized; restore them after any write.
            state.refresh_status();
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

rhetsim_kit::register_component!(class::kpu_class, KPU_CLASS_REGISTRATION);
