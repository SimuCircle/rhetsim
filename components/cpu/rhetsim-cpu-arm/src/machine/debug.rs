//! DebugBackend implementation and diagnostic register access for the
//! AArch64 CPU.

use crate::isa::arch::ExceptionLevel;
use crate::isa::sysreg::{
    self, SysRegFile, SYSREG_CURRENTEL, SYSREG_DAIF, SYSREG_FPCR, SYSREG_FPSR, SYSREG_NZCV,
    SYSREG_SPSEL,
};
use crate::machine::state::ArmCpu;
use rhetsim_kit::backend::execution::{DebugBackend, StepResult};
use rhetsim_kit::error::{OmniError, OmniResult};
use std::collections::BTreeSet;

/// Register IDs follow the CPU-as-unit debug contract: X0..X31 are 0..31
/// (X31 is the active SP), F0..F31 (the low 64 bits of V0..V31) are 32..63,
/// PC is 64, system registers are at [`DEBUG_REG_SYSREG_BASE`] + encoding,
/// and vector registers occupy two 64-bit words at
/// [`DEBUG_REG_VREG_BASE`] + 2*N (low) and +1 (high).
pub const DEBUG_REG_X0: u64 = 0;
pub const DEBUG_REG_X30: u64 = 30;
pub const DEBUG_REG_X31: u64 = 31;
pub const DEBUG_REG_F0: u64 = 32;
pub const DEBUG_REG_F31: u64 = 63;
pub const DEBUG_REG_PC: u64 = 64;
pub const DEBUG_REG_SYSREG_BASE: u64 = 0x10000;
/// Compatibility alias for the system-register debug window.
pub const DEBUG_REG_CSR_BASE: u64 = DEBUG_REG_SYSREG_BASE;
pub const DEBUG_REG_VREG_BASE: u64 = 0x2000;

const DEBUG_REG_VREG_END: u64 = DEBUG_REG_VREG_BASE + 64;

/// Per-hart debugger state. Breakpoints are not architectural state and are
/// intentionally excluded from unit snapshots.
#[derive(Default)]
pub(crate) struct DebugState {
    pub(crate) breakpoints: BTreeSet<u64>,
}

fn unknown_debug_reg(reg_id: u64) -> OmniError {
    OmniError::InvalidConfig(format!("unknown AArch64 debug register id 0x{reg_id:x}"))
}

fn debug_sysreg_encoding(reg_id: u64) -> Option<u16> {
    let offset = reg_id.checked_sub(DEBUG_REG_SYSREG_BASE)?;
    (offset <= 0xFFFF).then_some(offset as u16)
}

fn debug_vreg_slot(reg_id: u64) -> Option<(usize, usize)> {
    if !(DEBUG_REG_VREG_BASE..DEBUG_REG_VREG_END).contains(&reg_id) {
        return None;
    }
    let offset = reg_id - DEBUG_REG_VREG_BASE;
    Some(((offset / 2) as usize, (offset % 2) as usize))
}

impl ArmCpu {
    fn debug_read_sysreg(&self, encoding: u16) -> OmniResult<u64> {
        match encoding {
            SYSREG_NZCV => Ok(u64::from(self.arch.pstate.nzcv)),
            SYSREG_DAIF => Ok(u64::from(self.arch.pstate.daif)),
            SYSREG_SPSEL => Ok(u64::from(
                self.arch.pstate.el == ExceptionLevel::El1 && self.arch.pstate.sp_sel,
            )),
            SYSREG_CURRENTEL => Ok(u64::from(self.arch.pstate.el.as_u8()) << 2),
            SYSREG_FPCR => Ok(self.arch.fp_simd.fpcr),
            SYSREG_FPSR => Ok(self.arch.fp_simd.fpsr),
            _ => self
                .arch
                .sysregs
                .read_plain(encoding)
                .or_else(|| {
                    if encoding == sysreg::SYSREG_CNTPCT_EL0
                        || encoding == sysreg::SYSREG_CNTVCT_EL0
                    {
                        Some(self.current_timer_counter())
                    } else if encoding == sysreg::SYSREG_CNTP_CVAL_EL0 {
                        Some(self.arch.sysregs.cntp_cval_el0)
                    } else if encoding == sysreg::SYSREG_CNTV_CVAL_EL0 {
                        Some(self.arch.sysregs.cntv_cval_el0)
                    } else if encoding == sysreg::SYSREG_CNTP_TVAL_EL0 {
                        Some(
                            (self
                                .arch
                                .sysregs
                                .cntp_cval_el0
                                .wrapping_sub(self.current_timer_counter())
                                as u32) as u64,
                        )
                    } else if encoding == sysreg::SYSREG_CNTV_TVAL_EL0 {
                        Some(
                            (self
                                .arch
                                .sysregs
                                .cntv_cval_el0
                                .wrapping_sub(self.current_timer_counter())
                                as u32) as u64,
                        )
                    } else if encoding == sysreg::SYSREG_CNTP_CTL_EL0 {
                        let status = u64::from(
                            self.current_timer_counter() >= self.arch.sysregs.cntp_cval_el0,
                        );
                        Some((self.arch.sysregs.cntp_ctl_el0 & 0x3) | (status << 2))
                    } else if encoding == sysreg::SYSREG_CNTV_CTL_EL0 {
                        let status = u64::from(
                            self.current_timer_counter() >= self.arch.sysregs.cntv_cval_el0,
                        );
                        Some((self.arch.sysregs.cntv_ctl_el0 & 0x3) | (status << 2))
                    } else {
                        None
                    }
                })
                .ok_or(OmniError::NotSupported("AArch64 system register read")),
        }
    }

    fn debug_write_sysreg(&mut self, encoding: u16, value: u64) -> OmniResult<()> {
        match encoding {
            SYSREG_NZCV => {
                self.arch.pstate.nzcv = (value as u32) & 0xF000_0000;
                Ok(())
            }
            SYSREG_DAIF => {
                self.arch.pstate.daif = (value as u32) & 0x3C0;
                Ok(())
            }
            SYSREG_SPSEL => {
                self.arch.pstate.sp_sel = value & 1 != 0;
                Ok(())
            }
            SYSREG_CURRENTEL => Err(OmniError::NotSupported("CURRENTEL read-only")),
            SYSREG_FPCR => {
                self.arch.fp_simd.fpcr = value;
                Ok(())
            }
            SYSREG_FPSR => {
                self.arch.fp_simd.fpsr = value;
                Ok(())
            }
            sysreg::SYSREG_CNTP_TVAL_EL0 => {
                let counter = self.current_timer_counter();
                self.arch.sysregs.cntp_cval_el0 = counter.wrapping_add(value as i32 as i64 as u64);
                Ok(())
            }
            sysreg::SYSREG_CNTV_TVAL_EL0 => {
                let counter = self.current_timer_counter();
                self.arch.sysregs.cntv_cval_el0 = counter.wrapping_add(value as i32 as i64 as u64);
                Ok(())
            }
            _ if self.arch.sysregs.write_plain(encoding, value) => {
                if encoding == sysreg::SYSREG_SCTLR_EL1
                    || encoding == sysreg::SYSREG_TTBR0_EL1
                    || encoding == sysreg::SYSREG_TTBR1_EL1
                    || encoding == sysreg::SYSREG_TCR_EL1
                    || encoding == sysreg::SYSREG_MAIR_EL1
                {
                    self.mmu.flush_all();
                    if let Some(jit) = self.jit.as_mut() {
                        jit.invalidate_all();
                    }
                }
                Ok(())
            }
            _ => Err(OmniError::NotSupported("AArch64 system register write")),
        }
    }
}

impl DebugBackend for ArmCpu {
    fn read_reg(&self, reg_id: u64) -> OmniResult<u64> {
        if reg_id <= DEBUG_REG_X30 {
            return Ok(self.arch.x[reg_id as usize]);
        }
        if reg_id == DEBUG_REG_X31 {
            return Ok(self.arch.active_sp());
        }
        if (DEBUG_REG_F0..=DEBUG_REG_F31).contains(&reg_id) {
            let reg = (reg_id - DEBUG_REG_F0) as usize;
            return Ok(self.arch.fp_simd.v[reg][0]);
        }
        if reg_id == DEBUG_REG_PC {
            return Ok(self.arch.pc);
        }
        if let Some(encoding) = debug_sysreg_encoding(reg_id) {
            return self.debug_read_sysreg(encoding);
        }
        if let Some((reg, word)) = debug_vreg_slot(reg_id) {
            return Ok(self.arch.fp_simd.v[reg][word]);
        }
        Err(unknown_debug_reg(reg_id))
    }

    fn write_reg(&mut self, reg_id: u64, val: u64) -> OmniResult<()> {
        if reg_id <= DEBUG_REG_X30 {
            self.arch.x[reg_id as usize] = val;
            return Ok(());
        }
        if reg_id == DEBUG_REG_X31 {
            self.arch.set_active_sp(val);
            return Ok(());
        }
        if (DEBUG_REG_F0..=DEBUG_REG_F31).contains(&reg_id) {
            let reg = (reg_id - DEBUG_REG_F0) as usize;
            self.arch.fp_simd.v[reg][0] = val;
            return Ok(());
        }
        if reg_id == DEBUG_REG_PC {
            self.arch.pc = val;
            return Ok(());
        }
        if let Some(encoding) = debug_sysreg_encoding(reg_id) {
            return self.debug_write_sysreg(encoding, val);
        }
        if let Some((reg, word)) = debug_vreg_slot(reg_id) {
            self.arch.fp_simd.v[reg][word] = val;
            return Ok(());
        }
        Err(unknown_debug_reg(reg_id))
    }

    fn pc(&self) -> u64 {
        self.arch.pc
    }

    fn insert_breakpoint(&mut self, addr: u64) -> OmniResult<()> {
        self.debug.breakpoints.insert(addr);
        Ok(())
    }

    fn remove_breakpoint(&mut self, addr: u64) -> OmniResult<()> {
        self.debug.breakpoints.remove(&addr);
        Ok(())
    }

    fn single_step(&mut self) -> OmniResult<StepResult> {
        if self.arch.halted {
            return Err(OmniError::InvalidState(
                "cannot single-step a halted AArch64 CPU".into(),
            ));
        }
        let before_esr = self.arch.sysregs.esr_el1;
        self.execute_one_instruction();
        let esr = self.arch.sysregs.esr_el1;
        if esr != before_esr && (esr >> 26) & 0x3F != 0 {
            return Ok(StepResult::Exception(((esr >> 26) & 0x3F) as u32));
        }
        if esr != before_esr {
            return Ok(StepResult::Exception(0));
        }
        if self.debug.breakpoints.contains(&self.arch.pc) {
            return Ok(StepResult::Breakpoint(self.arch.pc));
        }
        Ok(StepResult::Ok)
    }
}

// Keep imports used when new system registers are added without touching the
// snapshot layout.
#[allow(dead_code)]
fn _assert_sysreg(_: &SysRegFile, _: u16) {}
