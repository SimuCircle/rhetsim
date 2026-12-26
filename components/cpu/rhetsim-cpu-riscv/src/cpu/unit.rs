//! Unit, machine-control and execution-backend contracts for the RISC-V CPU.

use crate::cpu::snapshot::RISCV_SNAPSHOT_VERSION;
use crate::cpu::state::RiscvCpu;
use crate::engine::jit::JitEngine;
use crate::engine::mttcg::RiscvMttcgHart;
use rhetsim_kit::boot::MachineCoreControl;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::DirectMemory;
use rhetsim_kit::rhetsim_core::snapshot::UnitSnapshot;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, SnapshotStore, Unit, UnitId};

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

    // The trait hands a raw pointer across the component boundary; this
    // implementation only wraps it in a handle (no dereference here), under
    // the documented `set_direct_memory` backing-lifetime contract.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn set_direct_memory(&mut self, ptr: *mut u8, base: u64, size: u64) {
        // SAFETY: the `MachineCoreControl::set_direct_memory` contract
        // requires `ptr` to address a stable `size`-byte buffer mapped at
        // guest physical `base` that outlives the CPU (or until it is
        // disabled); the handle never dereferences outside that range and is
        // cleared by `disable_direct_memory`.
        let direct = unsafe { DirectMemory::new(ptr, base, size) };
        self.enable_direct_memory(direct);
    }

    fn configure_boot_handoff(
        &mut self,
        hart_index: usize,
        aux_entry: Option<u64>,
        local_core_view: bool,
    ) -> RhetResult<()> {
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

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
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

    fn reset(&mut self) -> RhetResult<()> {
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
}

impl SnapshotStore for RiscvCpu {
    fn save_snapshot(&self) -> RhetResult<UnitSnapshot> {
        Ok(UnitSnapshot {
            unit_id: self.id.clone(),
            version: RISCV_SNAPSHOT_VERSION,
            data: self.save_snapshot_data(),
        })
    }

    fn load_snapshot(&mut self, snap: &UnitSnapshot) -> RhetResult<()> {
        if snap.unit_id != self.id {
            return Err(RhetError::SnapshotError(format!(
                "RISC-V snapshot unit id '{}' does not match '{}'",
                snap.unit_id, self.id
            )));
        }
        if snap.version != RISCV_SNAPSHOT_VERSION {
            return Err(RhetError::SnapshotError(format!(
                "unsupported RISC-V snapshot version {} (expected {})",
                snap.version, RISCV_SNAPSHOT_VERSION
            )));
        }
        self.load_snapshot_data(&snap.data)
    }
}

unit_capabilities! {
    RiscvCpu {
        execution_backend: |this| {
            Some(this)
        },
        debug_backend: |this| {
            Some(this)
        },
        snapshot: |this| {
            Some(this)
        },
        mttcg_hart: |this, hart, platform| {
            Some(Box::new(RiscvMttcgHart::new(*this, hart, platform)))
        },
        metrics_source: |this| {
            Some(this)
        },
        boot_protocol: |this| {
            Some(this)
        },
        machine_control: |this| {
            Some(this)
        },
    }
}
