//! GPGPU — functional accelerator with control registers, VRAM, and command processing.

pub mod class;
pub mod cmd_proc;
pub mod sm;
pub mod vram_ctrl;

pub use class::{gpgpu_class, GpgpuConfig, GPGPU_METRICS, KIND};

use crate::cmd_proc::GpgpuCtrl;
pub use crate::cmd_proc::GpgpuTiming;
use crate::vram_ctrl::GpgpuVram;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::backend::transaction::{
    Completion, Request, RequestOp, TransactionEngine, TransactionId,
};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::metrics::{MetricDesc, MetricSample, MetricsSource};
use rhetsim_kit::unit::{Unit, UnitCaps, UnitId};
use std::sync::Arc;

pub struct Gpgpu {
    id: UnitId,
    ctrl: Arc<GpgpuCtrl>,
    vram: Arc<GpgpuVram>,
}

impl Gpgpu {
    pub fn new(id: &str, vram_size: usize) -> Self {
        let vram = Arc::new(GpgpuVram::new(vram_size));
        let ctrl = Arc::new(GpgpuCtrl::new(Arc::clone(&vram)));
        Self {
            id: UnitId::new(id),
            ctrl,
            vram,
        }
    }

    /// Create a GPGPU with an analytical timing model.
    pub fn with_timing(id: &str, vram_size: usize, timing: GpgpuTiming) -> Self {
        let vram = Arc::new(GpgpuVram::new(vram_size));
        let ctrl = Arc::new(GpgpuCtrl::with_timing(Arc::clone(&vram), Some(timing)));
        Self {
            id: UnitId::new(id),
            ctrl,
            vram,
        }
    }

    /// The analytical timing model, if configured.
    pub fn timing(&self) -> Option<GpgpuTiming> {
        self.ctrl.timing()
    }

    pub fn ctrl(&self) -> &GpgpuCtrl {
        &self.ctrl
    }
    pub fn vram(&self) -> &GpgpuVram {
        self.vram.as_ref()
    }

    pub fn ctrl_arc(&self) -> Arc<GpgpuCtrl> {
        Arc::clone(&self.ctrl)
    }
    pub fn vram_arc(&self) -> Arc<GpgpuVram> {
        Arc::clone(&self.vram)
    }

    /// Submit a kernel and return its completion.
    pub fn submit_kernel(
        &self,
        entry: u64,
        grid: [u32; 3],
        block: [u32; 3],
    ) -> OmniResult<Completion> {
        self.ctrl.submit(Request::new(RequestOp::Kernel {
            entry,
            grid,
            block,
            args: 0,
        }))
    }

    /// Submit a kernel and return its transaction id for later polling.
    pub fn submit_kernel_async(
        &self,
        entry: u64,
        grid: [u32; 3],
        block: [u32; 3],
    ) -> OmniResult<TransactionId> {
        self.ctrl.submit_async(Request::new(RequestOp::Kernel {
            entry,
            grid,
            block,
            args: 0,
        }))
    }
}

impl TransactionEngine for Gpgpu {
    fn submit(&self, request: Request) -> OmniResult<Completion> {
        self.ctrl.submit(request)
    }

    fn submit_async(&self, request: Request) -> OmniResult<TransactionId> {
        self.ctrl.submit_async(request)
    }

    fn poll_completion(&self) -> Option<Completion> {
        self.ctrl.poll_completion()
    }

    fn pending(&self) -> usize {
        self.ctrl.pending()
    }
}

impl Unit for Gpgpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE | UnitCaps::ADDRESSABLE | UnitCaps::TRANSACTIONAL
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }

    fn as_transaction_engine(&self) -> Option<&dyn TransactionEngine> {
        Some(self)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.ctrl.reset();
        self.vram.reset()
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self)
    }
}

impl MetricsSource for Gpgpu {
    fn metric_descs(&self) -> &[MetricDesc] {
        class::GPGPU_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let (kernels, steps, bytes, last_duration_ns) = self.ctrl.counters();
        vec![
            MetricSample {
                name: "kernels",
                value: kernels,
            },
            MetricSample {
                name: "steps",
                value: steps,
            },
            MetricSample {
                name: "bytes",
                value: bytes,
            },
            MetricSample {
                name: "last_duration_ns",
                value: last_duration_ns,
            },
        ]
    }
}

impl ExecutionBackend for Gpgpu {
    fn exec(&mut self, _budget_ns: u64) -> OmniResult<u64> {
        self.ctrl.process_command()
    }

    fn reset(&mut self) -> OmniResult<()> {
        Unit::reset(self)
    }

    fn save_state(&self) -> OmniResult<Vec<u8>> {
        Err(OmniError::NotSupported("gpgpu snapshot"))
    }

    fn load_state(&mut self, _data: &[u8]) -> OmniResult<()> {
        Err(OmniError::NotSupported("gpgpu snapshot"))
    }

    fn backend_name(&self) -> &'static str {
        "gpgpu-functional"
    }
}

rhetsim_kit::register_component!(class::gpgpu_class, GPGPU_CLASS_REGISTRATION);
