//! AArch64 instruction execution semantics over `ArchState` + `MemoryOps`.

use crate::isa::arch::{ArchState, ExceptionLevel, StepOutcome};
use crate::isa::decode::{
    BarrierKind, BitfieldOp, Cond, ExtendType, Instruction, LoadStoreKind, OneSourceOp, ShiftType,
    WriteBack,
};
use crate::isa::fp::{
    dup_element, dup_general, fp_binary, fp_compare, fp_cvt_from_int, fp_cvt_int, fp_cvt_precision,
    fp_expand_imm, fp_fma, fp_read, fp_unary, fp_write, set_vec_bits, vec_bin, vec_bits, vec_movi,
};
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{AccessFault, AccessType, TlbInvalidation};
use crate::isa::sysreg::{
    self, SYSREG_CNTFRQ_EL0, SYSREG_CNTKCTL_EL1, SYSREG_CNTPCTSS_EL0, SYSREG_CNTPCT_EL0,
    SYSREG_CNTP_CTL_EL0, SYSREG_CNTP_CVAL_EL0, SYSREG_CNTP_TVAL_EL0, SYSREG_CNTVCTSS_EL0,
    SYSREG_CNTVCT_EL0, SYSREG_CNTV_CTL_EL0, SYSREG_CNTV_CVAL_EL0, SYSREG_CNTV_TVAL_EL0,
    SYSREG_CURRENTEL, SYSREG_DAIF, SYSREG_FPCR, SYSREG_FPSR, SYSREG_NZCV, SYSREG_SPSEL,
    SYSREG_SP_EL0, SYSREG_SP_EL1,
};

mod fp_simd;
mod integer;
mod memory;
mod system;

impl ArchState {
    fn apply_shift(val: u64, shift: ShiftType, amount: u8, width: u32) -> u64 {
        let mask = if width == 64 { u64::MAX } else { 0xFFFF_FFFF };
        let amount = if width == 64 {
            u32::from(amount) & 63
        } else {
            u32::from(amount) & 31
        };
        match shift {
            ShiftType::Lsl => val.wrapping_shl(amount) & mask,
            ShiftType::Lsr => ((val & mask) >> amount) & mask,
            ShiftType::Asr => {
                if width == 64 {
                    ((val as i64) >> amount) as u64
                } else {
                    (((val as u32 as i32) >> amount) as u32) as u64
                }
            }
            ShiftType::Ror => {
                if width == 64 {
                    val.rotate_right(amount)
                } else {
                    u64::from((val as u32).rotate_right(amount))
                }
            }
        }
    }

    fn set_nzcv_add(&mut self, a: u64, b: u64, result: u64, sf: bool) {
        let (n, z, c, v) = if sf {
            let n = (result >> 63) & 1;
            let z = (result == 0) as u64;
            let c = (result < a) as u64;
            let v = (((a ^ !b) & (a ^ result)) >> 63) & 1;
            (n, z, c, v)
        } else {
            let a32 = a as u32;
            let b32 = b as u32;
            let r32 = result as u32;
            let n = ((r32 >> 31) & 1) as u64;
            let z = (r32 == 0) as u64;
            let c = ((a32 as u64) + (b32 as u64) > 0xFFFF_FFFF) as u64;
            let v = ((((a32 ^ !b32) & (a32 ^ r32)) >> 31) & 1) as u64;
            (n, z, c, v)
        };
        self.pstate.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
    }

    fn set_nzcv_add_carry(&mut self, a: u64, b: u64, carry: bool, result: u64, sf: bool) {
        let (n, z, c, v) = if sf {
            let n = (result >> 63) & 1;
            let z = (result == 0) as u64;
            let sum = u128::from(a) + u128::from(b) + u128::from(carry);
            let c = ((sum >> 64) & 1) as u64;
            let signed = (a as i64 as i128) + (b as i64 as i128) + i128::from(carry);
            let v = (signed != (result as i64 as i128)) as u64;
            (n, z, c, v)
        } else {
            let a32 = a as u32;
            let b32 = b as u32;
            let r32 = result as u32;
            let n = ((r32 >> 31) & 1) as u64;
            let z = (r32 == 0) as u64;
            let sum = u64::from(a32) + u64::from(b32) + u64::from(carry);
            let c = (sum >> 32) & 1;
            let signed = i64::from(a32 as i32) + i64::from(b32 as i32) + i64::from(carry);
            let v = (signed != i64::from(r32 as i32)) as u64;
            (n, z, c, v)
        };
        self.pstate.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
    }

    fn set_nzcv_sub(&mut self, a: u64, b: u64, result: u64, sf: bool) {
        let (n, z, c, v) = if sf {
            let n = (result >> 63) & 1;
            let z = (result == 0) as u64;
            let c = (a >= b) as u64;
            let v = (((a ^ b) & (a ^ result)) >> 63) & 1;
            (n, z, c, v)
        } else {
            let a32 = a as u32;
            let b32 = b as u32;
            let r32 = result as u32;
            let n = ((r32 >> 31) & 1) as u64;
            let z = (r32 == 0) as u64;
            let c = (a32 >= b32) as u64;
            let v = ((((a32 ^ b32) & (a32 ^ r32)) >> 31) & 1) as u64;
            (n, z, c, v)
        };
        self.pstate.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
    }

    fn set_nzcv_logic(&mut self, result: u64, sf: bool) {
        let (n, z) = if sf {
            (((result >> 63) & 1), (result == 0) as u64)
        } else {
            (
                (((result as u32) >> 31) & 1) as u64,
                (result as u32 == 0) as u64,
            )
        };
        self.pstate.nzcv = ((n << 3 | z << 2) << 28) as u32;
    }

    fn cond_holds(&self, cond: Cond) -> bool {
        let n = (self.pstate.nzcv >> 31) & 1 != 0;
        let z = (self.pstate.nzcv >> 30) & 1 != 0;
        let c = (self.pstate.nzcv >> 29) & 1 != 0;
        let v = (self.pstate.nzcv >> 28) & 1 != 0;
        match cond {
            Cond::Eq => z,
            Cond::Ne => !z,
            Cond::Cs => c,
            Cond::Cc => !c,
            Cond::Mi => n,
            Cond::Pl => !n,
            Cond::Vs => v,
            Cond::Vc => !v,
            Cond::Hi => c && !z,
            Cond::Ls => !c || z,
            Cond::Ge => n == v,
            Cond::Lt => n != v,
            Cond::Gt => !z && n == v,
            Cond::Le => z || n != v,
            Cond::Al | Cond::Nv => true,
        }
    }

    fn trunc32(val: u64) -> u64 {
        val & 0xFFFF_FFFF
    }

    fn try_load(&mut self, mem: &mut dyn MemoryOps, va: u64, size: usize) -> Option<u64> {
        match mem.load(self, va, size, AccessType::Load) {
            Ok(value) => Some(value),
            Err(fault) => {
                self.take_access_fault(fault);
                None
            }
        }
    }

    fn try_store(&mut self, mem: &mut dyn MemoryOps, va: u64, size: usize, value: u64) -> bool {
        match mem.store(self, va, size, value) {
            Ok(()) => true,
            Err(fault) => {
                self.take_access_fault(fault);
                false
            }
        }
    }

    fn extend_register(value: u64, extend: ExtendType) -> u64 {
        match extend {
            ExtendType::Uxtb => value & 0xFF,
            ExtendType::Uxth => value & 0xFFFF,
            ExtendType::Uxtw => value & 0xFFFF_FFFF,
            ExtendType::Uxtx => value,
            ExtendType::Sxtb => (value as u8 as i8 as i64) as u64,
            ExtendType::Sxth => (value as u16 as i16 as i64) as u64,
            ExtendType::Sxtw => (value as u32 as i32 as i64) as u64,
            ExtendType::Sxtx => value,
        }
    }

    fn signed_load_value(raw: u64, bytes: usize, sf: bool) -> u64 {
        let value = match bytes {
            1 => raw as u8 as i8 as i64 as u64,
            2 => raw as u16 as i16 as i64 as u64,
            4 => raw as u32 as i32 as i64 as u64,
            _ => raw,
        };
        if sf {
            value
        } else {
            Self::trunc32(value)
        }
    }

    fn exec_load_store_reg(
        &mut self,
        mem: &mut dyn MemoryOps,
        kind: LoadStoreKind,
        rt: u8,
        addr: u64,
    ) -> bool {
        match kind {
            LoadStoreKind::Str64 => self.try_store(mem, addr, 8, self.read_gpr(rt)),
            LoadStoreKind::Str32 => self.try_store(mem, addr, 4, self.read_gpr(rt)),
            LoadStoreKind::Strb => self.try_store(mem, addr, 1, self.read_gpr(rt) & 0xFF),
            LoadStoreKind::Strh => self.try_store(mem, addr, 2, self.read_gpr(rt) & 0xFFFF),
            LoadStoreKind::Ldr64 => match self.try_load(mem, addr, 8) {
                Some(val) => {
                    self.write_gpr(rt, val);
                    true
                }
                None => false,
            },
            LoadStoreKind::Ldr32 => match self.try_load(mem, addr, 4) {
                Some(val) => {
                    self.write_gpr(rt, Self::trunc32(val));
                    true
                }
                None => false,
            },
            LoadStoreKind::Ldrb => match self.try_load(mem, addr, 1) {
                Some(val) => {
                    self.write_gpr(rt, val & 0xFF);
                    true
                }
                None => false,
            },
            LoadStoreKind::Ldrh => match self.try_load(mem, addr, 2) {
                Some(val) => {
                    self.write_gpr(rt, val & 0xFFFF);
                    true
                }
                None => false,
            },
            LoadStoreKind::Ldrsw => match self.try_load(mem, addr, 4) {
                Some(raw) => {
                    self.write_gpr(rt, raw as u32 as i32 as i64 as u64);
                    true
                }
                None => false,
            },
            LoadStoreKind::Ldrsb64 | LoadStoreKind::Ldrsb32 => match self.try_load(mem, addr, 1) {
                Some(raw) => {
                    self.write_gpr(
                        rt,
                        Self::signed_load_value(raw, 1, kind == LoadStoreKind::Ldrsb64),
                    );
                    true
                }
                None => false,
            },
            LoadStoreKind::Ldrsh64 | LoadStoreKind::Ldrsh32 => match self.try_load(mem, addr, 2) {
                Some(raw) => {
                    self.write_gpr(
                        rt,
                        Self::signed_load_value(raw, 2, kind == LoadStoreKind::Ldrsh64),
                    );
                    true
                }
                None => false,
            },
        }
    }

    fn effective_address(&self, rn: u8, offset: i64, wb: WriteBack) -> (u64, Option<u64>) {
        let base = self.read_gpr_or_sp(rn);
        let updated = base.wrapping_add(offset as u64);
        match wb {
            WriteBack::None => (updated, None),
            WriteBack::Pre => (updated, Some(updated)),
            WriteBack::Post => (base, Some(updated)),
        }
    }

    fn fp_read_mem(&mut self, mem: &mut dyn MemoryOps, addr: u64, bytes: u8) -> Option<[u64; 2]> {
        match bytes {
            16 => {
                let lo = self.try_load(mem, addr, 8)?;
                let hi = self.try_load(mem, addr.wrapping_add(8), 8)?;
                Some([lo, hi])
            }
            8 => Some([self.try_load(mem, addr, 8)?, 0]),
            4 => Some([self.try_load(mem, addr, 4)? & 0xFFFF_FFFF, 0]),
            2 => Some([self.try_load(mem, addr, 2)? & 0xFFFF, 0]),
            _ => Some([0, 0]),
        }
    }

    fn fp_write_mem(&mut self, mem: &mut dyn MemoryOps, addr: u64, bytes: u8, reg: u8) -> bool {
        let [lo, hi] = self.fp_simd.v[reg as usize];
        match bytes {
            16 => {
                if !self.try_store(mem, addr, 8, lo) {
                    return false;
                }
                self.try_store(mem, addr.wrapping_add(8), 8, hi)
            }
            8 => self.try_store(mem, addr, 8, lo),
            4 => self.try_store(mem, addr, 4, lo),
            2 => self.try_store(mem, addr, 2, lo),
            _ => true,
        }
    }

    fn timer_istatus(counter: u64, cval: u64) -> u64 {
        u64::from(counter >= cval)
    }

    fn read_sysreg_value(&mut self, mem: &mut dyn MemoryOps, sysreg: u16) -> Option<u64> {
        match sysreg {
            SYSREG_NZCV => Some(self.pstate.nzcv as u64),
            SYSREG_DAIF => Some(self.pstate.daif as u64),
            SYSREG_SP_EL0 => Some(self.sp_el0),
            SYSREG_SP_EL1 => Some(self.sp_el1),
            SYSREG_SPSEL => Some(u64::from(
                self.pstate.el == ExceptionLevel::El1 && self.pstate.sp_sel,
            )),
            SYSREG_CURRENTEL => Some(u64::from(self.pstate.el.as_u8()) << 2),
            SYSREG_CNTFRQ_EL0 | SYSREG_CNTKCTL_EL1 => self.sysregs.read_plain(sysreg),
            SYSREG_FPCR => Some(self.fp_simd.fpcr),
            SYSREG_FPSR => Some(self.fp_simd.fpsr),
            SYSREG_CNTPCT_EL0 | SYSREG_CNTVCT_EL0 | SYSREG_CNTPCTSS_EL0 | SYSREG_CNTVCTSS_EL0 => {
                Some(mem.timer_ticks(self))
            }
            SYSREG_CNTP_CTL_EL0 => {
                let counter = mem.timer_ticks(self);
                let status = Self::timer_istatus(counter, self.sysregs.cntp_cval_el0);
                Some((self.sysregs.cntp_ctl_el0 & 0x3) | (status << 2))
            }
            SYSREG_CNTV_CTL_EL0 => {
                let counter = mem.timer_ticks(self);
                let status = Self::timer_istatus(counter, self.sysregs.cntv_cval_el0);
                Some((self.sysregs.cntv_ctl_el0 & 0x3) | (status << 2))
            }
            SYSREG_CNTP_CVAL_EL0 => Some(self.sysregs.cntp_cval_el0),
            SYSREG_CNTV_CVAL_EL0 => Some(self.sysregs.cntv_cval_el0),
            SYSREG_CNTP_TVAL_EL0 => {
                let counter = mem.timer_ticks(self);
                Some((self.sysregs.cntp_cval_el0.wrapping_sub(counter) as u32) as u64)
            }
            SYSREG_CNTV_TVAL_EL0 => {
                let counter = mem.timer_ticks(self);
                Some((self.sysregs.cntv_cval_el0.wrapping_sub(counter) as u32) as u64)
            }
            _ if sysreg::SysRegFile::is_icc(sysreg) => mem.read_sysreg(self, sysreg),
            _ => self.sysregs.read_plain(sysreg),
        }
    }

    fn write_sysreg_value(&mut self, mem: &mut dyn MemoryOps, sysreg: u16, val: u64) -> bool {
        match sysreg {
            SYSREG_NZCV => {
                self.pstate.nzcv = (val as u32) & 0xF000_0000;
                true
            }
            SYSREG_DAIF => {
                self.pstate.daif = (val as u32) & 0x3C0;
                true
            }
            SYSREG_SP_EL0 => {
                self.sp_el0 = val;
                true
            }
            SYSREG_SP_EL1 => {
                self.sp_el1 = val;
                true
            }
            SYSREG_SPSEL => {
                self.pstate.sp_sel = val & 1 != 0;
                true
            }
            SYSREG_FPCR => {
                self.fp_simd.fpcr = val;
                true
            }
            SYSREG_FPSR => {
                self.fp_simd.fpsr = val;
                true
            }
            SYSREG_CNTP_TVAL_EL0 => {
                let counter = mem.timer_ticks(self);
                self.sysregs.cntp_cval_el0 = counter.wrapping_add(val as i32 as i64 as u64);
                true
            }
            SYSREG_CNTV_TVAL_EL0 => {
                let counter = mem.timer_ticks(self);
                self.sysregs.cntv_cval_el0 = counter.wrapping_add(val as i32 as i64 as u64);
                true
            }
            _ if sysreg::SysRegFile::is_icc(sysreg) => mem.write_sysreg(self, sysreg, val),
            _ => self.sysregs.write_plain(sysreg, val),
        }
    }

    fn known_sysreg(&self, encoding: u16) -> bool {
        matches!(
            encoding,
            SYSREG_NZCV
                | SYSREG_DAIF
                | SYSREG_SPSEL
                | SYSREG_CURRENTEL
                | SYSREG_SP_EL0
                | SYSREG_SP_EL1
                | SYSREG_FPCR
                | SYSREG_FPSR
        ) || self.sysregs.is_known(encoding)
    }

    pub fn execute(&mut self, mem: &mut dyn MemoryOps, insn: Instruction) {
        if self.pstate.el == ExceptionLevel::El0
            && (self.sysregs.cpacr_el1 >> 20) & 3 != 3
            && insn.is_fp_simd()
        {
            self.take_sync_exception(0x07, 0, None, self.pc);
            return;
        }

        if self.execute_integer(mem, insn) {
            return;
        }
        if self.execute_memory(mem, insn) {
            return;
        }
        if self.execute_system(mem, insn) {
            return;
        }
        if self.execute_fp_simd(mem, insn) {
            return;
        }
        self.take_undefined_instruction();
    }
}

#[allow(dead_code)]
fn _assert_barrier(_: BarrierKind) {}
