//! Debug backend, diagnostic accessors and JIT statistics for the RISC-V CPU.

use crate::cpu::state::RiscvCpu;
use crate::isa::csr;
use rhetsim_kit::backend::execution::{DebugBackend, StepResult};
use rhetsim_kit::error::{RhetError, RhetResult};
use std::collections::BTreeSet;

/// Debug register IDs: `x0..x31` are `0..31`, `f0..f31` are `32..63`, and
/// `PC` is `64`. CSR address `n` is exposed at [`DEBUG_REG_CSR_BASE`] + `n`;
/// vector register `vN` is exposed as two 64-bit words at
/// [`DEBUG_REG_VREG_BASE`] + `2 * N` (low) and `+ 1` (high).
pub const DEBUG_REG_X0: u64 = 0;
pub const DEBUG_REG_X31: u64 = 31;
pub const DEBUG_REG_F0: u64 = 32;
pub const DEBUG_REG_F31: u64 = 63;
pub const DEBUG_REG_PC: u64 = 64;
pub const DEBUG_REG_CSR_BASE: u64 = 0x1000;
pub const DEBUG_REG_VREG_BASE: u64 = 0x2000;

pub(crate) const DEBUG_REG_VREG_END: u64 = DEBUG_REG_VREG_BASE + 64;

/// Per-hart debugger state. Breakpoints are not architectural state and are
/// intentionally excluded from unit snapshots.
#[derive(Default)]
pub(crate) struct DebugState {
    pub(crate) breakpoints: BTreeSet<u64>,
}

fn unknown_debug_reg(reg_id: u64) -> RhetError {
    RhetError::InvalidConfig(format!("unknown RISC-V debug register id 0x{reg_id:x}"))
}

fn debug_csr_addr(reg_id: u64) -> Option<u16> {
    let offset = reg_id.checked_sub(DEBUG_REG_CSR_BASE)?;
    (offset <= 0xFFF).then_some(offset as u16)
}

fn debug_vreg_slot(reg_id: u64) -> Option<(usize, usize)> {
    if !(DEBUG_REG_VREG_BASE..DEBUG_REG_VREG_END).contains(&reg_id) {
        return None;
    }
    let offset = reg_id - DEBUG_REG_VREG_BASE;
    Some(((offset / 2) as usize, (offset % 2) as usize))
}

impl RiscvCpu {
    /// Read guest physical memory. Intended for tests and diagnostics; normal
    /// data access goes through the MMU and the bus.
    pub fn read_phys(&self, addr: u64, size: usize) -> u64 {
        self.phys_read(addr, size)
    }

    /// JIT counters `(compiled blocks, executions, invalidations, fallbacks)`
    /// when the JIT is enabled.
    pub fn jit_stats(&self) -> Option<(u64, u64, u64, u64)> {
        self.jit.as_ref().map(|jit| {
            let (compiles, executions, invalidations) = jit.stats();
            (compiles, executions, invalidations, jit.fallback_count())
        })
    }

    /// Diagnostic counters for JIT slow memory helpers: `(slow_loads, slow_stores)`.
    pub fn slow_memory_counts(&self) -> (u64, u64) {
        (self.slow_loads, self.slow_stores)
    }

    /// JIT V2.2 chaining diagnostics: `(runs, block calls, slot misses)`.
    pub fn jit_chain_stats(&self) -> Option<(u64, u64, u64)> {
        self.jit.as_ref().map(|jit| jit.chain_stats())
    }

    fn debug_write_csr(&mut self, addr: u16, val: u64) {
        let old_mstatus = self.arch.csr.mstatus;
        self.arch.csr.write(addr, val);
        match addr {
            csr::SATP => {
                self.satp_writes += 1;
                self.arch.tlb.flush();
                self.arch.flush_fast_tlb();
            }
            csr::MSTATUS | csr::SSTATUS => {
                let changed =
                    csr::MSTATUS_MPRV | csr::MSTATUS_MPP_MASK | csr::MSTATUS_SUM | csr::MSTATUS_MXR;
                if (old_mstatus ^ self.arch.csr.mstatus) & changed != 0 {
                    self.arch.tlb.flush();
                    self.arch.flush_fast_tlb();
                }
            }
            csr::PMPCFG0 | csr::PMPCFG2 | csr::MSECCFG | 0x3B0..=0x3BF => {
                self.arch.tlb.flush();
                self.arch.flush_fast_tlb();
                if let Some(jit) = self.jit.as_mut() {
                    jit.invalidate_all();
                }
            }
            _ => {}
        }
    }
}

impl DebugBackend for RiscvCpu {
    fn read_reg(&self, reg_id: u64) -> RhetResult<u64> {
        if reg_id <= DEBUG_REG_X31 {
            return Ok(self.arch.regs[reg_id as usize]);
        }
        if (DEBUG_REG_F0..=DEBUG_REG_F31).contains(&reg_id) {
            return Ok(self.arch.fregs[(reg_id - DEBUG_REG_F0) as usize]);
        }
        if reg_id == DEBUG_REG_PC {
            return Ok(self.arch.pc);
        }
        if let Some(addr) = debug_csr_addr(reg_id) {
            return self
                .arch
                .csr
                .read(addr, self.time())
                .ok_or(RhetError::NotSupported("RISC-V CSR read"));
        }
        if let Some((reg, word)) = debug_vreg_slot(reg_id) {
            return Ok(self.arch.vregs[reg][word]);
        }
        Err(unknown_debug_reg(reg_id))
    }

    fn write_reg(&mut self, reg_id: u64, val: u64) -> RhetResult<()> {
        if reg_id <= DEBUG_REG_X31 {
            if reg_id != 0 {
                self.arch.regs[reg_id as usize] = val;
            }
            return Ok(());
        }
        if (DEBUG_REG_F0..=DEBUG_REG_F31).contains(&reg_id) {
            self.arch.fregs[(reg_id - DEBUG_REG_F0) as usize] = val;
            return Ok(());
        }
        if reg_id == DEBUG_REG_PC {
            self.arch.pc = val;
            return Ok(());
        }
        if let Some(addr) = debug_csr_addr(reg_id) {
            self.debug_write_csr(addr, val);
            return Ok(());
        }
        if let Some((reg, word)) = debug_vreg_slot(reg_id) {
            self.arch.vregs[reg][word] = val;
            return Ok(());
        }
        Err(unknown_debug_reg(reg_id))
    }

    fn pc(&self) -> u64 {
        self.arch.pc
    }

    fn insert_breakpoint(&mut self, addr: u64) -> RhetResult<()> {
        self.debug.breakpoints.insert(addr);
        Ok(())
    }

    fn remove_breakpoint(&mut self, addr: u64) -> RhetResult<()> {
        self.debug.breakpoints.remove(&addr);
        Ok(())
    }

    fn single_step(&mut self) -> RhetResult<StepResult> {
        if self.arch.halted {
            return Err(RhetError::InvalidState(
                "cannot single-step a halted RISC-V CPU".into(),
            ));
        }
        let before_pc = self.arch.pc;
        let before_mcause = self.arch.csr.mcause;
        let before_mepc = self.arch.csr.mepc;
        let before_scause = self.arch.csr.scause;
        let before_sepc = self.arch.csr.sepc;
        let before_count = self.arch.insn_count;

        self.arch.wfi_pulse = false;
        if self.arch.irq_check_pending {
            self.arch.irq_check_pending = false;
            self.check_interrupt();
            if self.arch.halted {
                return Ok(StepResult::Exception(
                    (self.arch.csr.mcause & 0x7FFF_FFFF) as u32,
                ));
            }
        }
        self.step_one_interp();
        let ran = self.arch.insn_count.saturating_sub(before_count);
        let minstret_ran = if self.arch.suppress_instret {
            self.arch.suppress_instret = false;
            ran.saturating_sub(1)
        } else {
            ran
        };
        self.arch.csr.advance_counters_split(ran, minstret_ran);

        // Traps update the relevant cause/epc pair atomically; a guest CSR
        // write can only touch one of the two registers in one instruction.
        let s_trap = self.arch.csr.sepc == before_pc
            && (self.arch.csr.scause != before_scause || self.arch.csr.sepc != before_sepc);
        let m_trap = self.arch.csr.mepc == before_pc
            && (self.arch.csr.mcause != before_mcause || self.arch.csr.mepc != before_mepc);
        let cause = if s_trap {
            Some(self.arch.csr.scause)
        } else if m_trap {
            Some(self.arch.csr.mcause)
        } else {
            None
        };
        if let Some(cause) = cause {
            return Ok(StepResult::Exception((cause & 0x7FFF_FFFF) as u32));
        }
        if self.debug.breakpoints.contains(&self.arch.pc) {
            return Ok(StepResult::Breakpoint(self.arch.pc));
        }
        Ok(StepResult::Ok)
    }
}

impl Drop for RiscvCpu {
    fn drop(&mut self) {
        if !tracing::enabled!(target: "rhetsim::jit", tracing::Level::DEBUG) {
            return;
        }
        let (compiles, executions, invalidations) =
            self.jit.as_ref().map(|j| j.stats()).unwrap_or((0, 0, 0));
        let compile_ns = self
            .jit
            .as_ref()
            .map(|jit| jit.compile_time_ns())
            .unwrap_or(0);
        let (fast_hits, fast_misses) = self
            .jit
            .as_ref()
            .map(|jit| jit.cache_stats())
            .unwrap_or((0, 0));
        let hot_threshold = self
            .jit
            .as_ref()
            .map(|jit| jit.hot_threshold())
            .unwrap_or(0);
        let tier_skips = self.jit.as_ref().map(|jit| jit.tier_skips()).unwrap_or(0);
        let fallbacks = self
            .jit
            .as_ref()
            .map(|jit| jit.fallback_count())
            .unwrap_or(0);
        let engine = match self.jit.as_ref() {
            Some(jit) if jit.is_v2() => "v2",
            Some(_) => "v1",
            None => "none",
        };
        let (chain_runs, chain_tbs, chain_misses) = self
            .jit
            .as_ref()
            .map(|jit| jit.chain_stats())
            .unwrap_or((0, 0, 0));
        tracing::debug!(
            target: "rhetsim::jit",
            hart = self.csr.mhartid,
            engine = %engine,
            execs = executions,
            compiles,
            invalidations,
            compile_ms = compile_ns as f64 / 1_000_000.0,
            avg_compile_us = compile_ns as f64 / compiles.max(1) as f64 / 1_000.0,
            fast_hits,
            fast_misses,
            hot = hot_threshold,
            tier_skips,
            fallbacks,
            slow_loads = self.slow_loads,
            slow_stores = self.slow_stores,
            chain_runs,
            chain_tbs,
            chain_misses,
            sfence = self.sfence_count,
            satp = self.satp_writes,
            "jit-stats"
        );
    }
}
