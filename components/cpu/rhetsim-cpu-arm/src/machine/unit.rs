//! Unit and execution-backend contracts for the AArch64 CPU.

use crate::engine::mttcg::ArmMttcgHart;
use crate::isa::arch::ArchState;
use crate::isa::sysreg::SysRegFile;
use crate::machine::metrics::ARM_CPU_METRICS;
use crate::machine::snapshot::{
    load_arm_snapshot_data, save_arm_snapshot_data, ARM_SNAPSHOT_VERSION,
};
use crate::machine::state::ArmCpu;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::backend::mttcg::MttcgPlatform;
use rhetsim_kit::boot::{BootProtocol, MachineCoreControl};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::metrics::{MetricSample, MetricsSource};
use rhetsim_kit::rhetsim_core::snapshot::UnitSnapshot;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};

pub(crate) const OLD_STATE_LEN: usize = 31 * 8 + 8 + 8 + 4 + 1;
const EXT_HEADER_LEN: usize = 4 + 8 + 8 + 1 + 1;
const FP_STATE_LEN: usize = 32 * 2 * 8 + 8 + 8;

pub(crate) fn sysreg_list(regs: &SysRegFile) -> [u64; 25] {
    [
        regs.sctlr_el1,
        regs.ttbr0_el1,
        regs.ttbr1_el1,
        regs.tcr_el1,
        regs.mair_el1,
        regs.vbar_el1,
        regs.esr_el1,
        regs.far_el1,
        regs.elr_el1,
        regs.spsr_el1,
        regs.cpacr_el1,
        regs.contextidr_el1,
        regs.tpidr_el0,
        regs.tpidr_el1,
        regs.tpidrro_el0,
        regs.cntfrq_el0,
        regs.cntp_ctl_el0,
        regs.cntp_cval_el0,
        regs.cntv_ctl_el0,
        regs.cntv_cval_el0,
        regs.cntkctl_el1,
        regs.midr_el1,
        regs.mpidr_el1,
        regs.revidr_el1,
        regs.ctr_el0,
    ]
}

pub(crate) fn set_sysreg_list(regs: &mut SysRegFile, values: &[u64; 25]) {
    regs.sctlr_el1 = values[0];
    regs.ttbr0_el1 = values[1];
    regs.ttbr1_el1 = values[2];
    regs.tcr_el1 = values[3];
    regs.mair_el1 = values[4];
    regs.vbar_el1 = values[5];
    regs.esr_el1 = values[6];
    regs.far_el1 = values[7];
    regs.elr_el1 = values[8];
    regs.spsr_el1 = values[9];
    regs.cpacr_el1 = values[10];
    regs.contextidr_el1 = values[11];
    regs.tpidr_el0 = values[12];
    regs.tpidr_el1 = values[13];
    regs.tpidrro_el0 = values[14];
    regs.cntfrq_el0 = values[15];
    regs.cntp_ctl_el0 = values[16];
    regs.cntp_cval_el0 = values[17];
    regs.cntv_ctl_el0 = values[18];
    regs.cntv_cval_el0 = values[19];
    regs.cntkctl_el1 = values[20];
    regs.midr_el1 = values[21];
    regs.mpidr_el1 = values[22];
    regs.revidr_el1 = values[23];
    regs.ctr_el0 = values[24];
}

impl MachineCoreControl for ArmCpu {
    fn set_jit_enabled(&mut self, enabled: bool) {
        ArmCpu::set_jit_enabled(self, enabled);
    }

    fn set_jit_hot_threshold(&mut self, threshold: u32) {
        ArmCpu::set_jit_hot_threshold(self, threshold);
    }

    fn configure_boot_handoff(
        &mut self,
        hart_index: usize,
        aux_entry: Option<u64>,
        _local_core_view: bool,
    ) -> OmniResult<()> {
        if let Some(entry) = aux_entry {
            if hart_index > 0 {
                self.arch.set_pc(entry);
            }
        }
        if self.boot_entry.is_some() {
            self.hart_id = hart_index as u32;
            self.arch.sysregs.set_mpidr_hart(hart_index as u32);
            self.configure_spin_table_hart(hart_index);
        }
        Ok(())
    }

    fn entry_pc(&self) -> Option<u64> {
        Some(self.arch.pc())
    }
}

impl Unit for ArmCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-cpu-arm"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::SNAPSHOTTABLE
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self)
    }

    fn save_snapshot(&self) -> OmniResult<UnitSnapshot> {
        Ok(UnitSnapshot {
            unit_id: self.id.clone(),
            version: ARM_SNAPSHOT_VERSION,
            data: save_arm_snapshot_data(self),
        })
    }

    fn load_snapshot(&mut self, snap: &UnitSnapshot) -> OmniResult<()> {
        if snap.unit_id != self.id {
            return Err(OmniError::SnapshotError(format!(
                "AArch64 snapshot unit id '{}' does not match '{}'",
                snap.unit_id, self.id
            )));
        }
        if snap.version != ARM_SNAPSHOT_VERSION {
            return Err(OmniError::SnapshotError(format!(
                "unsupported AArch64 snapshot version {} (expected {})",
                snap.version, ARM_SNAPSHOT_VERSION
            )));
        }
        load_arm_snapshot_data(self, &snap.data)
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

    fn as_machine_control(&mut self) -> Option<&mut dyn MachineCoreControl> {
        Some(self)
    }

    fn into_mttcg_hart(
        self: Box<Self>,
        hart: usize,
        platform: std::sync::Arc<dyn MttcgPlatform>,
    ) -> Option<Box<dyn rhetsim_kit::backend::mttcg::MttcgHart>> {
        Some(Box::new(ArmMttcgHart::new(*self, hart, platform)))
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.arch.reset(self.mem_base);
        self.timer_ppi_asserted = [false; 2];
        self.spin_table_wait = None;
        self.jit_fault = None;
        self.mmu.flush_all();
        self.tlb_invalidations = 0;
        self.exceptions = 0;
        self.interrupts = 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }
}

impl MetricsSource for ArmCpu {
    fn metric_descs(&self) -> &[rhetsim_kit::metrics::MetricDesc] {
        ARM_CPU_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        let (compiled, executed, invalidations) = self
            .jit
            .as_ref()
            .map(|jit| jit.stats())
            .unwrap_or((0, 0, 0));
        let fallbacks = self
            .jit
            .as_ref()
            .map(|jit| jit.fallback_count())
            .unwrap_or(0);
        vec![
            MetricSample {
                name: "instructions",
                value: self.arch.insn_count,
            },
            MetricSample {
                name: "jit_blocks_compiled",
                value: compiled,
            },
            MetricSample {
                name: "jit_blocks_executed",
                value: executed,
            },
            MetricSample {
                name: "jit_invalidations",
                value: invalidations,
            },
            MetricSample {
                name: "jit_fallbacks",
                value: fallbacks,
            },
            MetricSample {
                name: "tlb_invalidations",
                value: self.tlb_invalidations,
            },
            MetricSample {
                name: "exceptions",
                value: self.exceptions,
            },
            MetricSample {
                name: "interrupts",
                value: self.interrupts,
            },
        ]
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
        let mut state = Vec::with_capacity(OLD_STATE_LEN + EXT_HEADER_LEN + 25 * 8);
        for r in &self.arch.x {
            state.extend_from_slice(&r.to_le_bytes());
        }
        state.extend_from_slice(&self.arch.sp().to_le_bytes());
        state.extend_from_slice(&self.arch.pc.to_le_bytes());
        state.extend_from_slice(&self.arch.pstate.nzcv.to_le_bytes());
        state.push(self.arch.halted as u8);

        state.extend_from_slice(&self.arch.pstate.daif.to_le_bytes());
        state.extend_from_slice(&self.arch.sp_el0.to_le_bytes());
        state.extend_from_slice(&self.arch.sp_el1.to_le_bytes());
        state.push(self.arch.pstate.el.as_u8());
        state.push(self.arch.pstate.sp_sel as u8);
        for value in sysreg_list(&self.arch.sysregs) {
            state.extend_from_slice(&value.to_le_bytes());
        }
        for reg in &self.arch.fp_simd.v {
            for value in reg {
                state.extend_from_slice(&value.to_le_bytes());
            }
        }
        state.extend_from_slice(&self.arch.fp_simd.fpcr.to_le_bytes());
        state.extend_from_slice(&self.arch.fp_simd.fpsr.to_le_bytes());
        Ok(state)
    }

    fn load_state(&mut self, data: &[u8]) -> OmniResult<()> {
        if data.len() < OLD_STATE_LEN {
            return Err(OmniError::SnapshotError("aarch64 state too short".into()));
        }
        let mut arch = ArchState::new(self.mem_base);
        let read_u64 = |off: usize| -> u64 {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[off..off + 8]);
            u64::from_le_bytes(buf)
        };
        for (i, reg) in arch.x.iter_mut().enumerate() {
            *reg = read_u64(i * 8);
        }
        let sp = read_u64(248);
        arch.pc = read_u64(256);
        let mut buf4 = [0u8; 4];
        buf4.copy_from_slice(&data[264..268]);
        arch.pstate.nzcv = u32::from_le_bytes(buf4);
        arch.halted = data[268] != 0;
        arch.pstate.el = crate::isa::arch::ExceptionLevel::El1;
        arch.pstate.sp_sel = true;
        arch.sp_el1 = sp;

        if data.len() >= OLD_STATE_LEN + EXT_HEADER_LEN {
            let base = OLD_STATE_LEN;
            buf4.copy_from_slice(&data[base..base + 4]);
            arch.pstate.daif = u32::from_le_bytes(buf4);
            arch.sp_el0 = read_u64(base + 4);
            arch.sp_el1 = read_u64(base + 12);
            arch.pstate.el = if data[base + 20] == 0 {
                crate::isa::arch::ExceptionLevel::El0
            } else {
                crate::isa::arch::ExceptionLevel::El1
            };
            arch.pstate.sp_sel = data[base + 21] != 0;
            let sys_base = base + EXT_HEADER_LEN;
            if data.len() >= sys_base + 25 * 8 {
                let mut values = [0u64; 25];
                for (i, slot) in values.iter_mut().enumerate() {
                    *slot = read_u64(sys_base + i * 8);
                }
                set_sysreg_list(&mut arch.sysregs, &values);
                let fp_base = sys_base + 25 * 8;
                if data.len() >= fp_base + FP_STATE_LEN {
                    let mut offset = fp_base;
                    for reg in &mut arch.fp_simd.v {
                        for value in reg.iter_mut() {
                            *value = read_u64(offset);
                            offset += 8;
                        }
                    }
                    arch.fp_simd.fpcr = read_u64(offset);
                    arch.fp_simd.fpsr = read_u64(offset + 8);
                }
            }
        }
        self.arch = arch;
        self.timer_ppi_asserted = [false; 2];
        self.mmu.flush_all();
        self.tlb_invalidations = 0;
        self.exceptions = 0;
        self.interrupts = 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "aarch64-interp"
    }
}
