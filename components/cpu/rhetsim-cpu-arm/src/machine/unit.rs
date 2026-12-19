//! Unit and execution-backend contracts for the AArch64 CPU.

use crate::machine::state::ArmCpu;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::boot::BootProtocol;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};

impl Unit for ArmCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-cpu-arm"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        if let Some(hart) = ctx.hart_id {
            self.hart_id = hart;
            self.wire_hart_services(ctx, hart);
        }
        self.apply_boot_handoff();
        Ok(())
    }

    fn as_boot_protocol(&mut self) -> Option<&mut dyn BootProtocol> {
        Some(self)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.regs = [0; 31];
        self.sp = 0;
        self.pc = self.mem_base;
        self.nzcv = 0;
        self.daif = 0;
        self.vbar_el1 = 0;
        self.elr_el1 = 0;
        self.spsr_el1 = 0;
        self.halted = false;
        self.insn_count = 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }
}

impl ExecutionBackend for ArmCpu {
    fn exec(&mut self, budget_ns: u64) -> OmniResult<u64> {
        self.exec_budget(budget_ns)
    }

    fn reset(&mut self) -> OmniResult<()> {
        Unit::reset(self)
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
        let mut state = Vec::with_capacity(31 * 8 + 8 + 8 + 4 + 1);
        for r in &self.regs {
            state.extend_from_slice(&r.to_le_bytes());
        }
        state.extend_from_slice(&self.sp.to_le_bytes());
        state.extend_from_slice(&self.pc.to_le_bytes());
        state.extend_from_slice(&self.nzcv.to_le_bytes());
        state.push(self.halted as u8);
        Ok(state)
    }

    fn load_state(&mut self, data: &[u8]) -> OmniResult<()> {
        let min = 31 * 8 + 8 + 8 + 4 + 1;
        if data.len() < min {
            return Err(OmniError::SnapshotError("aarch64 state too short".into()));
        }
        for (i, reg) in self.regs.iter_mut().take(31).enumerate() {
            let off = i * 8;
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[off..off + 8]);
            *reg = u64::from_le_bytes(buf);
        }
        let mut buf8 = [0u8; 8];
        buf8.copy_from_slice(&data[248..256]);
        self.sp = u64::from_le_bytes(buf8);
        buf8.copy_from_slice(&data[256..264]);
        self.pc = u64::from_le_bytes(buf8);
        let mut buf4 = [0u8; 4];
        buf4.copy_from_slice(&data[264..268]);
        self.nzcv = u32::from_le_bytes(buf4);
        self.halted = data[268] != 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "aarch64-interp"
    }
}
