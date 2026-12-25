//! Machine-side implementation of the AArch64 ISA memory/environment contract.

use crate::engine::jit::ArmJitEngine;
use crate::isa::arch::{ArchState, ExclusiveAccess, StepOutcome};
use crate::isa::decode::{AtomicOp, BarrierKind};
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{AccessFault, AccessType, ArmMmu, TlbInvalidation};
use crate::isa::sysreg::{
    SysRegFile, SYSREG_ICC_AP1R0_EL1, SYSREG_ICC_BPR1, SYSREG_ICC_CTLR_EL1, SYSREG_ICC_DIR_EL1,
    SYSREG_ICC_EOIR1, SYSREG_ICC_IAR1, SYSREG_ICC_IGRPEN1, SYSREG_ICC_PMR, SYSREG_ICC_RPR_EL1,
    SYSREG_ICC_SGI1R_EL1, SYSREG_ICC_SRE_EL1,
};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::mem::{AtomicOp as CoreAtomicOp, MemAccessSize};
use rhetsim_kit::rhetsim_core::irq::{IrqController, TimerSource};
use rhetsim_kit::security::SecurityWorld;
use std::sync::Arc;

pub(crate) struct CpuOps<'a> {
    pub(crate) bus: &'a MemBus,
    pub(crate) mmu: &'a ArmMmu,
    pub(crate) jit: &'a mut Option<ArmJitEngine>,
    pub(crate) irq_controller: &'a Option<Arc<dyn IrqController>>,
    pub(crate) time_source: &'a Option<Arc<dyn TimerSource>>,
    pub(crate) hart_id: u32,
    pub(crate) tlb_invalidations: &'a mut u64,
}

pub(crate) fn access_size(size: usize) -> MemAccessSize {
    match size {
        1 => MemAccessSize::U8,
        2 => MemAccessSize::U16,
        4 => MemAccessSize::U32,
        8 => MemAccessSize::U64,
        _ => MemAccessSize::U8,
    }
}

pub(crate) fn value_mask(size: usize) -> u64 {
    if size >= 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}

fn mmu_enabled(state: &ArchState) -> bool {
    state.sysregs.sctlr_el1 & 1 != 0
}

impl CpuOps<'_> {
    fn translate_atomic(&self, state: &ArchState, va: u64) -> Result<u64, AccessFault> {
        if !mmu_enabled(state) {
            return Ok(va);
        }
        self.mmu
            .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Store)
    }

    fn read_phys(
        &self,
        addr: u64,
        size: usize,
        access: AccessType,
        va: u64,
    ) -> Result<u64, AccessFault> {
        self.bus
            .read(addr, access_size(size), 0, SecurityWorld::Normal)
            .map(|value| value & value_mask(size))
            .map_err(|_| AccessFault::external(access, va))
    }

    fn write_phys(
        &self,
        addr: u64,
        size: usize,
        value: u64,
        access: AccessType,
        va: u64,
    ) -> Result<(), AccessFault> {
        self.bus
            .write(addr, access_size(size), value, 0, SecurityWorld::Normal)
            .map_err(|_| AccessFault::external(access, va))
    }
}

pub(crate) fn clear_overlapping_reservation(state: &mut ArchState, addr: u64, size: usize) {
    if let Some(reservation) = state.exclusive {
        let res_end = reservation.addr.saturating_add(u64::from(reservation.size));
        let end = addr.saturating_add(size as u64);
        if addr < res_end && reservation.addr < end {
            state.exclusive = None;
        }
    }
}

/// Perform an LSE atomic read-modify-write through the memory bus atomics.
pub(crate) fn atomic_rmw_at(
    bus: &MemBus,
    pa: u64,
    va: u64,
    size: usize,
    operand: u64,
    op: AtomicOp,
) -> Result<u64, AccessFault> {
    let (core_op, src) = match op {
        AtomicOp::Add => (CoreAtomicOp::Add, operand),
        AtomicOp::Clr => (CoreAtomicOp::And, !operand),
        AtomicOp::Eor => (CoreAtomicOp::Xor, operand),
        AtomicOp::Set => (CoreAtomicOp::Or, operand),
        AtomicOp::SMax => (CoreAtomicOp::Max, operand),
        AtomicOp::SMin => (CoreAtomicOp::Min, operand),
        AtomicOp::UMax => (CoreAtomicOp::MaxU, operand),
        AtomicOp::UMin => (CoreAtomicOp::MinU, operand),
        AtomicOp::Swap => (CoreAtomicOp::Swap, operand),
    };
    bus.atomic_rmw(
        pa,
        access_size(size),
        core_op,
        src,
        0,
        SecurityWorld::Normal,
    )
    .map(|old| old & value_mask(size))
    .map_err(|_| AccessFault::external(AccessType::Store, va))
}

/// Perform an LSE compare-and-swap through the memory bus atomics.
pub(crate) fn compare_and_swap_at(
    bus: &MemBus,
    pa: u64,
    va: u64,
    size: usize,
    expected: u64,
    new: u64,
) -> Result<u64, AccessFault> {
    let mask = value_mask(size);
    bus.atomic_cas(
        pa,
        access_size(size),
        expected & mask,
        new & mask,
        0,
        SecurityWorld::Normal,
    )
    .map(|old| old & mask)
    .map_err(|_| AccessFault::external(AccessType::Store, va))
}

impl MemoryOps for CpuOps<'_> {
    fn instruction_fetch(&mut self, state: &mut ArchState, va: u64) -> Result<u32, AccessFault> {
        let pa =
            self.mmu
                .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Fetch)?;
        self.read_phys(pa, 4, AccessType::Fetch, va)
            .map(|value| value as u32)
    }

    fn load(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        _access: AccessType,
    ) -> Result<u64, AccessFault> {
        if !mmu_enabled(state) {
            return self.read_phys(va, size, AccessType::Load, va);
        }
        let page_offset = (va & 0xFFF) as usize;
        if page_offset + size <= 0x1000 {
            let pa =
                self.mmu
                    .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Load)?;
            return self.read_phys(pa, size, AccessType::Load, va);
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
            value |= (self.read_phys(pa, 1, AccessType::Load, byte_va)? & 0xFF) << (i * 8);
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
        clear_overlapping_reservation(state, va, size);
        if !mmu_enabled(state) {
            return self.write_phys(va, size, value, AccessType::Store, va);
        }
        let page_offset = (va & 0xFFF) as usize;
        if page_offset + size <= 0x1000 {
            let pa =
                self.mmu
                    .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Store)?;
            return self.write_phys(pa, size, value, AccessType::Store, va);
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
            self.write_phys(pa, 1, (value >> (i * 8)) & 0xFF, AccessType::Store, byte_va)?;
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
            SYSREG_ICC_SRE_EL1 => 1,
            SYSREG_ICC_CTLR_EL1 => u64::from(controller.eoi_mode(self.hart_id)) << 1,
            SYSREG_ICC_AP1R0_EL1 | SYSREG_ICC_DIR_EL1 | SYSREG_ICC_RPR_EL1
            | SYSREG_ICC_SGI1R_EL1 => 0,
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
            SYSREG_ICC_CTLR_EL1 => controller.set_eoi_mode(self.hart_id, value & 2 != 0),
            SYSREG_ICC_DIR_EL1 => controller.deactivate_interrupt(self.hart_id, value as u32),
            SYSREG_ICC_SGI1R_EL1 => {
                let intid = ((value >> 24) & 0xF) as u32;
                let broadcast = (value >> 40) & 1 != 0;
                if broadcast {
                    controller.send_private_irq(self.hart_id, 0, true, intid);
                } else {
                    let affinity = (u64::from((value >> 48) as u8) << 24)
                        | (u64::from((value >> 32) as u8) << 16)
                        | (u64::from((value >> 16) as u8) << 8);
                    let target_list = value & 0xFFFF;
                    for target in 0..16u32 {
                        if target_list & (1 << target) != 0 {
                            controller.send_private_irq(
                                self.hart_id,
                                affinity | u64::from(target),
                                false,
                                intid,
                            );
                        }
                    }
                }
            }
            SYSREG_ICC_SRE_EL1 | SYSREG_ICC_AP1R0_EL1 => {}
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
        // DMB/DSB/ISB all order prior and subsequent guest memory accesses on
        // this hart; ISB additionally flushes decoded/translated code.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        if matches!(kind, BarrierKind::Isb) {
            if let Some(jit) = self.jit.as_mut() {
                jit.invalidate_all();
            }
        }
    }

    fn wfi(&mut self, state: &mut ArchState) -> StepOutcome {
        state.wfi = true;
        StepOutcome::Wfi
    }

    fn exclusive_load(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        acquire: bool,
    ) -> Result<u64, AccessFault> {
        let value = self.load(state, va, size, AccessType::Load)?;
        let masked = value & value_mask(size);
        state.exclusive = Some(ExclusiveAccess {
            addr: va,
            size: size as u8,
            value: masked,
        });
        if acquire {
            self.barrier(state, BarrierKind::Dmb);
        }
        Ok(masked)
    }

    fn exclusive_store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
        release: bool,
    ) -> Result<bool, AccessFault> {
        let reservation = state.exclusive.take();
        let Some(reservation) = reservation else {
            return Ok(false);
        };
        if reservation.addr != va || reservation.size != size as u8 {
            return Ok(false);
        }
        let pa = if !mmu_enabled(state) {
            va
        } else {
            self.mmu
                .translate_state(&state.sysregs, state.pstate.el, va, AccessType::Store)?
        };
        if release {
            self.barrier(state, BarrierKind::Dmb);
        }
        let mask = value_mask(size);
        let expected = reservation.value & mask;
        match self.bus.atomic_cas(
            pa,
            access_size(size),
            expected,
            value & mask,
            0,
            SecurityWorld::Normal,
        ) {
            Ok(old) => Ok((old & mask) == expected),
            Err(_) => Err(AccessFault::external(AccessType::Store, va)),
        }
    }

    fn atomic_rmw(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        operand: u64,
        op: AtomicOp,
    ) -> Result<u64, AccessFault> {
        let pa = self.translate_atomic(state, va)?;
        clear_overlapping_reservation(state, va, size);
        atomic_rmw_at(self.bus, pa, va, size, operand, op)
    }

    fn compare_and_swap(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        expected: u64,
        new: u64,
    ) -> Result<u64, AccessFault> {
        let pa = self.translate_atomic(state, va)?;
        clear_overlapping_reservation(state, va, size);
        compare_and_swap_at(self.bus, pa, va, size, expected, new)
    }

    fn invalidate_icache(&mut self, _state: &mut ArchState, _va: Option<u64>) {
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
    }

    fn invalidate_tlb(&mut self, state: &mut ArchState, op: TlbInvalidation) {
        *self.tlb_invalidations += 1;
        self.mmu.invalidate(&state.sysregs, op);
    }
}
