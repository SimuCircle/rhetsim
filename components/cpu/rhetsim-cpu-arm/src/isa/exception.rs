//! AArch64 EL1/EL0 exception entry/return and syndrome encoding.

use crate::isa::arch::{ArchState, ExceptionLevel, PState};
use crate::isa::mmu::{AccessFault, AccessType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionKind {
    Sync,
    Irq,
    Fiq,
    SError,
}

impl ExceptionKind {
    fn vector_offset(self) -> u64 {
        match self {
            ExceptionKind::Sync => 0x000,
            ExceptionKind::Irq => 0x080,
            ExceptionKind::Fiq => 0x100,
            ExceptionKind::SError => 0x180,
        }
    }
}

pub const ESR_EC_UNKNOWN: u8 = 0x00;
pub const ESR_EC_SVC64: u8 = 0x15;
pub const ESR_EC_SYSREG_TRAP: u8 = 0x18;
pub const ESR_EC_INSTRUCTION_ABORT_LOWER: u8 = 0x20;
pub const ESR_EC_INSTRUCTION_ABORT_CURRENT: u8 = 0x21;
pub const ESR_EC_DATA_ABORT_LOWER: u8 = 0x24;
pub const ESR_EC_DATA_ABORT_CURRENT: u8 = 0x25;
pub const ESR_EC_BRK: u8 = 0x3C;

impl ArchState {
    /// Vector-table offset for the current EL/SP selection.
    pub fn vector_offset(&self, kind: ExceptionKind) -> u64 {
        let base = match self.pstate.el {
            ExceptionLevel::El0 => 0x400,
            ExceptionLevel::El1 => {
                if self.pstate.sp_sel {
                    0x200
                } else {
                    0x000
                }
            }
        };
        base + kind.vector_offset()
    }

    fn enter_exception(&mut self, kind: ExceptionKind, elr: u64) -> bool {
        let vector = self.sysregs.vbar_el1.wrapping_add(self.vector_offset(kind));
        if self.sysregs.vbar_el1 == 0 && kind == ExceptionKind::Sync {
            // Legacy bare-metal convention used by the existing CPU tests:
            // without a programmed vector table SVC/undefined instructions
            // halt the hart instead of branching into address zero.
            self.halted = true;
            return false;
        }
        self.sysregs.elr_el1 = elr;
        self.sysregs.spsr_el1 = self.pstate.to_spsr();
        self.exclusive = None;
        self.pstate.el = ExceptionLevel::El1;
        self.pstate.sp_sel = true;
        self.pstate.daif |= 0x3C0;
        self.pc = vector;
        true
    }

    pub(crate) fn take_sync_exception(&mut self, ec: u8, iss: u64, far: Option<u64>, elr: u64) {
        self.sysregs.esr_el1 = ((ec as u64) << 26) | (1 << 25) | (iss & 0x01FF_FFFF);
        if let Some(far) = far {
            self.sysregs.far_el1 = far;
        }
        self.enter_exception(ExceptionKind::Sync, elr);
    }

    pub(crate) fn take_svc(&mut self, imm: u16) {
        let elr = self.pc.wrapping_add(4);
        self.take_sync_exception(ESR_EC_SVC64, u64::from(imm), None, elr);
    }

    pub(crate) fn take_brk(&mut self, imm: u16) {
        let elr = self.pc;
        self.take_sync_exception(ESR_EC_BRK, u64::from(imm), None, elr);
    }

    pub(crate) fn take_undefined_instruction(&mut self) {
        let elr = self.pc;
        self.take_sync_exception(ESR_EC_UNKNOWN, 0, None, elr);
    }

    pub(crate) fn take_sysreg_trap(&mut self, iss: u64) {
        let elr = self.pc;
        self.take_sync_exception(ESR_EC_SYSREG_TRAP, iss, None, elr);
    }

    pub(crate) fn take_access_fault(&mut self, fault: AccessFault) {
        let el0 = self.pstate.el == ExceptionLevel::El0;
        let ec = match fault.access {
            AccessType::Fetch => {
                if el0 {
                    ESR_EC_INSTRUCTION_ABORT_LOWER
                } else {
                    ESR_EC_INSTRUCTION_ABORT_CURRENT
                }
            }
            AccessType::Load | AccessType::Store => {
                if el0 {
                    ESR_EC_DATA_ABORT_LOWER
                } else {
                    ESR_EC_DATA_ABORT_CURRENT
                }
            }
        };
        let mut iss = u64::from(fault.fsc & 0x3F);
        if matches!(fault.access, AccessType::Store) {
            iss |= 1 << 6; // WnR
        }
        let elr = if matches!(fault.access, AccessType::Fetch) {
            fault.va
        } else {
            self.pc
        };
        self.take_sync_exception(ec, iss, Some(fault.va), elr);
    }

    /// Deliver a pending IRQ to EL1.
    pub(crate) fn take_irq(&mut self) {
        let elr = self.pc;
        self.enter_exception(ExceptionKind::Irq, elr);
    }

    /// Apply the complete PSTATE update from SPSR_EL1 (ERET semantics).
    pub(crate) fn apply_eret_from_spsr(&mut self) -> bool {
        let spsr = self.sysregs.spsr_el1;
        let mut pstate = self.pstate;
        pstate.nzcv = (spsr as u32) & 0xF000_0000;
        pstate.daif = (spsr as u32) & 0x3C0;
        if !pstate.set_mode_from_spsr(spsr) {
            return false;
        }
        self.pstate = pstate;
        true
    }

    /// Apply only EL/SP-selection bits from SPSR_EL1 (used after JIT ERET,
    /// which already restored NZCV/DAIF).
    pub(crate) fn apply_spsr_mode(&mut self) -> bool {
        let spsr = self.sysregs.spsr_el1;
        self.pstate.set_mode_from_spsr(spsr)
    }
}

#[allow(dead_code)]
fn _assert_pstate(_: PState) {}
