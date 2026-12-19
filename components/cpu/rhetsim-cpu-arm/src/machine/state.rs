//! Hart state, construction and configuration for the AArch64 CPU.

use crate::engine::jit::ArmJitEngine;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::rhetsim_core::irq::{IrqController, IrqLineSource, TimerSource};
use rhetsim_kit::unit::UnitId;
use std::sync::Arc;

pub struct ArmCpu {
    pub(crate) id: UnitId,
    pub(crate) regs: [u64; 31], // X0-X30
    pub(crate) sp: u64,
    pub(crate) pc: u64,
    pub(crate) nzcv: u32, // bits [31:28] = N,Z,C,V
    pub(crate) daif: u32, // bits [9:6] = D,A,I,F
    pub(crate) vbar_el1: u64,
    pub(crate) elr_el1: u64,
    pub(crate) spsr_el1: u64,
    pub(crate) halted: bool,
    pub(crate) mem_base: u64,
    pub(crate) insn_count: u64,
    pub(crate) bus: Arc<MemBus>,
    pub(crate) irq_line: Option<Arc<dyn IrqLineSource>>,
    pub(crate) irq_controller: Option<Arc<dyn IrqController>>,
    pub(crate) time_source: Option<Arc<dyn TimerSource>>,
    pub(crate) hart_id: u32,
    pub(crate) boot_entry: Option<u64>,
    pub(crate) boot_dtb_addr: Option<u64>,
    pub(crate) jit: Option<ArmJitEngine>,
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn default_jit() -> Option<ArmJitEngine> {
    Some(ArmJitEngine::new())
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn default_jit() -> Option<ArmJitEngine> {
    None
}

impl ArmCpu {
    pub fn with_bus(id: &str, bus: Arc<MemBus>, mem_base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            regs: [0; 31],
            sp: 0,
            pc: mem_base,
            nzcv: 0,
            daif: 0,
            vbar_el1: 0,
            elr_el1: 0,
            spsr_el1: 0,
            halted: false,
            mem_base,
            insn_count: 0,
            bus,
            irq_line: None,
            irq_controller: None,
            time_source: None,
            hart_id: 0,
            boot_entry: None,
            boot_dtb_addr: None,
            jit: default_jit(),
        }
    }

    pub fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
    }

    pub fn set_sp(&mut self, sp: u64) {
        self.sp = sp;
    }

    pub fn set_jit_enabled(&mut self, enabled: bool) {
        if enabled {
            if self.jit.is_none() {
                self.jit = default_jit();
            }
        } else {
            self.jit = None;
        }
    }

    pub fn set_jit_hot_threshold(&mut self, threshold: u32) {
        if let Some(jit) = self.jit.as_mut() {
            jit.set_hot_threshold(threshold);
        }
    }

    /// (compiled blocks, block executions, invalidations) when the JIT is on.
    pub fn jit_stats(&self) -> Option<(u64, u64, u64)> {
        self.jit.as_ref().map(|jit| jit.stats())
    }

    pub fn pc(&self) -> u64 {
        self.pc
    }

    pub fn sp(&self) -> u64 {
        self.sp
    }

    pub fn reg(&self, idx: usize) -> u64 {
        self.regs[idx]
    }

    pub fn nzcv(&self) -> u32 {
        self.nzcv
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    pub fn insn_count(&self) -> u64 {
        self.insn_count
    }

    /// Current platform timer ticks, when a `TimerSource` was wired at realize.
    pub fn timer_ticks(&self) -> Option<u64> {
        self.time_source.as_ref().map(|timer| timer.time_ticks())
    }

    pub(crate) fn read_gpr(&self, r: u8) -> u64 {
        if r == 31 {
            0
        } else {
            self.regs[r as usize]
        }
    }

    pub(crate) fn read_gpr_or_sp(&self, r: u8) -> u64 {
        if r == 31 {
            self.sp
        } else {
            self.regs[r as usize]
        }
    }

    pub(crate) fn write_gpr(&mut self, r: u8, val: u64) {
        if r < 31 {
            self.regs[r as usize] = val;
        }
    }

    pub(crate) fn write_gpr_or_sp(&mut self, r: u8, val: u64) {
        if r == 31 {
            self.sp = val;
        } else {
            self.regs[r as usize] = val;
        }
    }
}
