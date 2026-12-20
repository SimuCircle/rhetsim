//! Unit, machine-control and execution-backend contracts for the RISC-V CPU.

use crate::engine::jit::JitEngine;
use crate::engine::mttcg::RiscvMttcgHart;
use crate::machine::snapshot::RISCV_SNAPSHOT_VERSION;
use crate::machine::state::RiscvCpu;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::boot::{BootProtocol, MachineCoreControl};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::metrics::MetricsSource;
use rhetsim_kit::rhetsim_core::snapshot::UnitSnapshot;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};

impl MachineCoreControl for RiscvCpu {
    fn set_jit_enabled(&mut self, enabled: bool) {
        if enabled {
            if self.jit.is_none() {
                let mut jit = JitEngine::new_for(self.cpu_type);
                if self.mttcg.is_some() {
                    jit.set_mttcg(true);
                }
                jit.set_misa_extensions(self.csr.misa);
                self.jit = Some(jit);
            }
        } else {
            self.jit = None;
        }
    }

    fn set_jit_hot_threshold(&mut self, threshold: u32) {
        if let Some(jit) = self.jit.as_mut() {
            jit.set_hot_threshold(threshold);
        }
    }

    fn set_direct_memory(&mut self, ptr: *mut u8, base: u64, size: u64) {
        if self.mttcg.is_none() {
            self.dram_host_ptr = Some((ptr as usize, base, size));
        }
    }

    fn configure_boot_handoff(
        &mut self,
        hart_index: usize,
        aux_entry: Option<u64>,
        local_core_view: bool,
    ) -> OmniResult<()> {
        if local_core_view {
            self.csr_mut().mhartid = 0;
            self.set_reg(10, 0);
        }
        if let Some(entry) = aux_entry {
            if hart_index > 0 {
                self.set_reg(11, 0);
                self.set_pc(entry);
            }
        }
        Ok(())
    }

    fn entry_pc(&self) -> Option<u64> {
        Some(self.pc())
    }
}

impl Unit for RiscvCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-cpu-riscv"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::SNAPSHOTTABLE
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        // The platform assigns executable-unit indices; use it as the guest
        // hart id and bus initiator.
        if let Some(hart) = ctx.hart_id {
            self.csr_mut().mhartid = u64::from(hart);
            self.initiator = hart;
            self.wire_hart_providers(ctx, hart);
            // Architecture handoff recorded by prepare_boot.
            self.apply_boot_handoff(hart);
        }
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.arch.reset(self.mem_base);
        self.stip_line_owned = false;
        self.ssip_line_owned = false;
        self.seip_line_owned = false;
        self.jit_fault = None;
        self.slow_loads = 0;
        self.slow_stores = 0;
        self.sfence_count = 0;
        self.satp_writes = 0;
        let misa = self.csr.misa;
        if let Some(jit) = self.jit.as_mut() {
            jit.set_misa_extensions(misa);
        }
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self)
    }

    fn save_snapshot(&self) -> OmniResult<UnitSnapshot> {
        Ok(UnitSnapshot {
            unit_id: self.id.clone(),
            version: RISCV_SNAPSHOT_VERSION,
            data: self.save_snapshot_data(),
        })
    }

    fn load_snapshot(&mut self, snap: &UnitSnapshot) -> OmniResult<()> {
        if snap.unit_id != self.id {
            return Err(OmniError::SnapshotError(format!(
                "RISC-V snapshot unit id '{}' does not match '{}'",
                snap.unit_id, self.id
            )));
        }
        if snap.version != RISCV_SNAPSHOT_VERSION {
            return Err(OmniError::SnapshotError(format!(
                "unsupported RISC-V snapshot version {} (expected {})",
                snap.version, RISCV_SNAPSHOT_VERSION
            )));
        }
        self.load_snapshot_data(&snap.data)
    }

    fn as_boot_protocol(&mut self) -> Option<&mut dyn BootProtocol> {
        Some(self)
    }

    fn as_machine_control(&mut self) -> Option<&mut dyn MachineCoreControl> {
        Some(self)
    }

    fn into_mttcg_hart(
        self: Box<Self>,
        hart: usize,
        platform: std::sync::Arc<dyn rhetsim_kit::backend::mttcg::MttcgPlatform>,
    ) -> Option<Box<dyn rhetsim_kit::backend::mttcg::MttcgHart>> {
        Some(Box::new(RiscvMttcgHart::new(*self, hart, platform)))
    }
}
