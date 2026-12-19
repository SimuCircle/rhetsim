//! Machine-side implementation of the AArch64 ISA memory/environment contract.

use crate::engine::jit::ArmJitEngine;
use crate::isa::arch::{ArchState, StepOutcome};
use crate::isa::decode::BarrierKind;
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{AccessFault, AccessType, ArmMmu, TlbInvalidation};
use crate::isa::sysreg::{
    SysRegFile, SYSREG_ICC_BPR1, SYSREG_ICC_EOIR1, SYSREG_ICC_IAR1, SYSREG_ICC_IGRPEN1,
    SYSREG_ICC_PMR,
};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::rhetsim_core::irq::{IrqController, TimerSource};
use rhetsim_kit::security::SecurityWorld;
use std::sync::Arc;

pub(crate) struct MachineOps<'a> {
    pub(crate) bus: &'a MemBus,
    pub(crate) mmu: &'a ArmMmu,
    pub(crate) jit: &'a mut Option<ArmJitEngine>,
    pub(crate) irq_controller: &'a Option<Arc<dyn IrqController>>,
    pub(crate) time_source: &'a Option<Arc<dyn TimerSource>>,
    pub(crate) hart_id: u32,
}

fn access_size(size: usize) -> MemAccessSize {
    match size {
        1 => MemAccessSize::U8,
        2 => MemAccessSize::U16,
        4 => MemAccessSize::U32,
        8 => MemAccessSize::U64,
        _ => MemAccessSize::U8,
    }
}

fn value_mask(size: usize) -> u64 {
    if size >= 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}

fn mmu_enabled(state: &ArchState) -> bool {
    state.sysregs.sctlr_el1 & 1 != 0
}

impl MachineOps<'_> {
    fn read_phys(&self, addr: u64, size: usize) -> u64 {
        self.bus
            .read(addr, access_size(size), 0, SecurityWorld::Normal)
            .unwrap_or(0)
            & value_mask(size)
    }

    fn write_phys(&self, addr: u64, size: usize, value: u64) {
        let _ = self
            .bus
            .write(addr, access_size(size), value, 0, SecurityWorld::Normal);
    }

    fn clear_overlapping_reservation(state: &mut ArchState, addr: u64, size: usize) {
        if let Some(reservation) = state.exclusive {
            let res_end = reservation.addr.saturating_add(u64::from(reservation.size));
            let end = addr.saturating_add(size as u64);
            if addr < res_end && reservation.addr < end {
                state.exclusive = None;
            }
        }
    }
}

impl MemoryOps for MachineOps<'_> {
    fn instruction_fetch(&mut self, state: &mut ArchState, va: u64) -> Result<u32, AccessFault> {
        let pa =
            self.mmu
                .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Fetch)?;
        Ok(self.read_phys(pa, 4) as u32)
    }

    fn load(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        _access: AccessType,
    ) -> Result<u64, AccessFault> {
        if !mmu_enabled(state) {
            return Ok(self.read_phys(va, size));
        }
        let page_offset = (va & 0xFFF) as usize;
        if page_offset + size <= 0x1000 {
            let pa =
                self.mmu
                    .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Load)?;
            return Ok(self.read_phys(pa, size));
        }
        let mut value = 0u64;
        for i in 0..size {
            let byte_va = va.wrapping_add(i as u64);
            let pa = self
                .mmu
                .translate_state(&state.sysregs, state.pstate.el, byte_va, AccessType::Load)
                .map_err(|mut fault| {
                    fault.va = byte_va;
                    fault
                })?;
            value |= (self.read_phys(pa, 1) & 0xFF) << (i * 8);
        }
        Ok(value)
    }

    fn store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), AccessFault> {
        Self::clear_overlapping_reservation(state, va, size);
        if !mmu_enabled(state) {
            self.write_phys(va, size, value);
            return Ok(());
        }
        let page_offset = (va & 0xFFF) as usize;
        if page_offset + size <= 0x1000 {
            let pa =
                self.mmu
                    .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Store)?;
            self.write_phys(pa, size, value);
            return Ok(());
        }
        for i in 0..size {
            let byte_va = va.wrapping_add(i as u64);
            let pa = self
                .mmu
                .translate_state(&state.sysregs, state.pstate.el, byte_va, AccessType::Store)
                .map_err(|mut fault| {
                    fault.va = byte_va;
                    fault
                })?;
            self.write_phys(pa, 1, (value >> (i * 8)) & 0xFF);
        }
        Ok(())
    }

    fn read_sysreg(&mut self, _state: &ArchState, encoding: u16) -> Option<u64> {
        if !SysRegFile::is_icc(encoding) {
            return None;
        }
        let Some(controller) = self.irq_controller.as_ref() else {
            return Some(0);
        };
        Some(match encoding {
            SYSREG_ICC_IAR1 => controller
                .acknowledge(self.hart_id)
                .map(u64::from)
                .unwrap_or(1023),
            SYSREG_ICC_PMR => u64::from(controller.priority_mask(self.hart_id)),
            SYSREG_ICC_BPR1 => u64::from(controller.binary_point(self.hart_id)),
            SYSREG_ICC_IGRPEN1 => u64::from(controller.group_enabled(self.hart_id)),
            _ => 0,
        })
    }

    fn write_sysreg(&mut self, _state: &mut ArchState, encoding: u16, value: u64) -> bool {
        if !SysRegFile::is_icc(encoding) {
            return false;
        }
        let Some(controller) = self.irq_controller.as_ref() else {
            return true;
        };
        match encoding {
            SYSREG_ICC_PMR => controller.set_priority_mask(self.hart_id, value as u8),
            SYSREG_ICC_EOIR1 => controller.end_of_interrupt(self.hart_id, value as u32),
            SYSREG_ICC_BPR1 => controller.set_binary_point(self.hart_id, value as u8),
            SYSREG_ICC_IGRPEN1 => controller.set_group_enabled(self.hart_id, value & 1 != 0),
            _ => {}
        }
        true
    }

    fn timer_ticks(&self, state: &ArchState) -> u64 {
        self.time_source
            .as_ref()
            .map(|timer| timer.time_ticks())
            .unwrap_or(state.insn_count)
    }

    fn barrier(&mut self, _state: &mut ArchState, kind: BarrierKind) {
        if matches!(kind, BarrierKind::Isb) {
            if let Some(jit) = self.jit.as_mut() {
                jit.invalidate_all();
            }
        }
    }

    fn wfi(&mut self, _state: &mut ArchState) -> StepOutcome {
        StepOutcome::Wfi
    }

    fn invalidate_tlb(&mut self, state: &mut ArchState, op: TlbInvalidation) {
        self.mmu.invalidate(&state.sysregs, op);
    }
}
