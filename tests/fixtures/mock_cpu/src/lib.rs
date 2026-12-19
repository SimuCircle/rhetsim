//! Mock CPU component — a minimal Unit + ExecutionBackend for testing.

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::backend::mttcg::{MttcgHart, MttcgPlatform};
use rhetsim_core::boot::BootContext;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::sync::Arc;

pub struct MockCpu {
    id: UnitId,
    cycles: u64,
    halted: bool,
}

impl MockCpu {
    pub fn new(id: &str) -> Self {
        Self {
            id: UnitId::new(id),
            cycles: 0,
            halted: false,
        }
    }

    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    pub fn halt(&mut self) {
        self.halted = true;
    }
}

impl Unit for MockCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "mock-cpu"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.cycles = 0;
        self.halted = false;
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }
}

impl ExecutionBackend for MockCpu {
    fn exec(&mut self, budget_ns: u64) -> OmniResult<u64> {
        if self.halted {
            return Ok(0);
        }
        self.cycles += budget_ns;
        Ok(budget_ns)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.cycles = 0;
        self.halted = false;
        Ok(())
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn resume(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn save_state(&self) -> OmniResult<Vec<u8>> {
        Ok(self.cycles.to_le_bytes().to_vec())
    }

    fn load_state(&mut self, data: &[u8]) -> OmniResult<()> {
        if data.len() < 8 {
            return Err(OmniError::SnapshotError(
                "mock-cpu state must be 8 bytes".into(),
            ));
        }
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&data[..8]);
        self.cycles = u64::from_le_bytes(buf);
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "mock"
    }
}

/// Component class metadata and factory for the mock CPU test fixture.
pub fn mock_cpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-cpu-mock", ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::EXECUTABLE)
        .roles(&[ComponentRole::Executable])
        .unit_factory(|ctx| Ok(Box::new(MockCpu::new(ctx.id.as_str()))))
        .build()
}

/// Canonical kind of the MTTCG-capable mock CPU fixture.
pub const MTTCG_KIND: &str = "rhetsim-cpu-mttcg-mock";

/// Minimal MTTCG hart that parks until a short timer deadline, then halts.
struct MockMttcgHart {
    halted: bool,
    waiting: bool,
    pending: bool,
    deadline: u64,
    platform: Arc<dyn MttcgPlatform>,
}

impl MttcgHart for MockMttcgHart {
    fn exec(&mut self, _slice: u64) -> Result<u64, String> {
        self.halted = true;
        Ok(0)
    }

    fn is_halted(&self) -> bool {
        self.halted
    }

    fn is_waiting_for_interrupt(&self) -> bool {
        self.waiting
    }

    fn sync_interrupts(&mut self) {
        self.pending = self.waiting && self.platform.mtime() >= self.deadline;
    }

    fn wake_from_wfi(&mut self) -> bool {
        if self.waiting && self.pending {
            self.waiting = false;
            self.pending = false;
            self.halted = true;
            true
        } else {
            false
        }
    }

    fn resume_from_wfi(&mut self) {
        self.waiting = false;
    }

    fn insn_count(&self) -> u64 {
        0
    }

    fn pc(&self) -> u64 {
        0
    }

    fn wake_deadline(&self, _horizon: u64) -> u64 {
        self.deadline
    }

    fn enable_mttcg(
        &mut self,
        _clock: Arc<std::sync::atomic::AtomicU64>,
        _fence_epoch: Arc<std::sync::atomic::AtomicU64>,
    ) {
    }

    fn reset_state(&mut self) -> Result<(), String> {
        self.halted = false;
        self.waiting = true;
        self.pending = false;
        Ok(())
    }

    fn reload_boot(&mut self, _boot: &BootContext) -> Result<(), String> {
        Ok(())
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

struct MockMttcgCpu {
    id: UnitId,
}

impl Unit for MockMttcgCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        MTTCG_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE
    }

    fn into_mttcg_hart(
        self: Box<Self>,
        _hart: usize,
        platform: Arc<dyn MttcgPlatform>,
    ) -> Option<Box<dyn MttcgHart>> {
        Some(Box::new(MockMttcgHart {
            halted: false,
            waiting: true,
            pending: false,
            deadline: 5,
            platform,
        }))
    }
}

/// Component class metadata and factory for the MTTCG mock CPU fixture.
pub fn mock_mttcg_cpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(MTTCG_KIND, ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::EXECUTABLE)
        .roles(&[ComponentRole::Executable])
        .unit_factory(|ctx| Ok(Box::new(MockMttcgCpu { id: ctx.id.clone() })))
        .build()
}
