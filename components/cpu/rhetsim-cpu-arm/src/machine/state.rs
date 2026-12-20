//! Hart state, construction and configuration for the AArch64 CPU.

use crate::engine::jit::ArmJitEngine;
use crate::isa::arch::ArchState;
use crate::isa::mmu::ArmMmu;
use crate::machine::debug::DebugState;
use crate::machine::ops::MachineOps;
use crate::system::config::{DEFAULT_SPIN_TABLE_OFFSET, SPIN_TABLE_HART_STRIDE};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::rhetsim_core::irq::{IrqController, IrqLineSource, TimerSource};
use rhetsim_kit::unit::UnitId;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

pub struct ArmCpu {
    pub(crate) id: UnitId,
    pub(crate) arch: ArchState,
    pub(crate) mem_base: u64,
    pub(crate) bus: Arc<MemBus>,
    pub(crate) mmu: ArmMmu,
    pub(crate) irq_line: Option<Arc<dyn IrqLineSource>>,
    pub(crate) irq_controller: Option<Arc<dyn IrqController>>,
    pub(crate) time_source: Option<Arc<dyn TimerSource>>,
    pub(crate) timer_ppi_asserted: [bool; 2],
    pub(crate) hart_id: u32,
    pub(crate) boot_entry: Option<u64>,
    pub(crate) boot_dtb_addr: Option<u64>,
    /// Base physical address of the per-hart spin-table mailbox page.
    pub(crate) spin_table_base: u64,
    /// When set, the hart polls this mailbox address before executing.
    pub(crate) spin_table_wait: Option<u64>,
    pub(crate) jit: Option<ArmJitEngine>,
    /// Guest access fault raised by a JIT memory helper, delivered on block exit.
    pub(crate) jit_fault: Option<crate::isa::mmu::AccessFault>,
    pub(crate) debug: DebugState,
    pub(crate) tlb_invalidations: u64,
    pub(crate) exceptions: u64,
    pub(crate) interrupts: u64,
}

impl Deref for ArmCpu {
    type Target = ArchState;

    fn deref(&self) -> &Self::Target {
        &self.arch
    }
}

impl DerefMut for ArmCpu {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.arch
    }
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
        let mmu = ArmMmu::new(bus.clone());
        Self {
            id: UnitId::new(id),
            arch: ArchState::new(mem_base),
            mem_base,
            bus,
            mmu,
            irq_line: None,
            irq_controller: None,
            time_source: None,
            timer_ppi_asserted: [false; 2],
            hart_id: 0,
            boot_entry: None,
            boot_dtb_addr: None,
            spin_table_base: mem_base.wrapping_add(DEFAULT_SPIN_TABLE_OFFSET),
            spin_table_wait: None,
            jit: default_jit(),
            jit_fault: None,
            debug: DebugState::default(),
            tlb_invalidations: 0,
            exceptions: 0,
            interrupts: 0,
        }
    }

    pub fn set_pc(&mut self, pc: u64) {
        self.arch.set_pc(pc);
    }

    pub fn set_sp(&mut self, sp: u64) {
        self.arch.set_sp(sp);
    }

    /// Set the base physical address of the spin-table release mailbox page.
    pub fn set_spin_table_base(&mut self, addr: u64) {
        self.spin_table_base = addr;
    }

    /// Base physical address of the spin-table release mailbox page.
    pub fn spin_table_base(&self) -> u64 {
        self.spin_table_base
    }

    /// Release mailbox address for `hart_index`.
    pub fn spin_table_release_addr(&self, hart_index: usize) -> u64 {
        self.spin_table_base
            .wrapping_add(hart_index as u64 * SPIN_TABLE_HART_STRIDE)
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
        self.arch.pc()
    }

    pub fn sp(&self) -> u64 {
        self.arch.sp()
    }

    pub fn reg(&self, idx: usize) -> u64 {
        self.arch.reg(idx)
    }

    pub fn nzcv(&self) -> u32 {
        self.arch.nzcv()
    }

    pub fn is_halted(&self) -> bool {
        self.arch.is_halted()
    }

    pub fn insn_count(&self) -> u64 {
        self.arch.insn_count()
    }

    /// Current platform timer ticks, when a `TimerSource` was wired at realize.
    pub fn timer_ticks(&self) -> Option<u64> {
        self.time_source.as_ref().map(|timer| timer.time_ticks())
    }

    /// Current Generic Timer counter value (platform timer or retired instructions).
    pub fn timer_counter(&self) -> u64 {
        self.current_timer_counter()
    }

    /// Whether a parked hart can be woken by an external interrupt source.
    pub fn has_external_wake_source(&self) -> bool {
        self.irq_line.is_some() || self.irq_controller.is_some()
    }

    /// Attach a generic timer source (normally wired by `realize`).
    pub fn wire_timer_source(&mut self, timer: Arc<dyn TimerSource>) {
        self.time_source = Some(timer);
    }

    /// Split architectural state from the machine environment for ISA execution.
    pub(crate) fn split_for_isa(&mut self) -> (&mut ArchState, MachineOps<'_>) {
        let ArmCpu {
            arch,
            bus,
            mmu,
            jit,
            irq_controller,
            time_source,
            hart_id,
            tlb_invalidations,
            ..
        } = self;
        let bus_ref: &MemBus = bus;
        (
            arch,
            MachineOps {
                bus: bus_ref,
                mmu,
                jit,
                irq_controller,
                time_source,
                hart_id: *hart_id,
                tlb_invalidations,
            },
        )
    }
}
