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
        match insn {
            // ── Data processing immediate ──────────────────────
            Instruction::AddImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::SubImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::AddsImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.set_nzcv_add(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::SubsImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.set_nzcv_sub(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::MovZ { sf, rd, imm, hw } => {
                let val = (imm as u64) << (hw as u64 * 16);
                let val = if sf { val } else { Self::trunc32(val) };
                self.write_gpr(rd, val);
                self.pc += 4;
            }
            Instruction::MovK { sf, rd, imm, hw } => {
                let shift = hw as u64 * 16;
                let mask = 0xFFFFu64 << shift;
                let old = self.read_gpr(rd);
                let val = (old & !mask) | ((imm as u64) << shift);
                let val = if sf { val } else { Self::trunc32(val) };
                self.write_gpr(rd, val);
                self.pc += 4;
            }
            Instruction::MovN { sf, rd, imm, hw } => {
                let val = !((imm as u64) << (hw as u64 * 16));
                let val = if sf { val } else { Self::trunc32(val) };
                self.write_gpr(rd, val);
                self.pc += 4;
            }
            // ── Logical immediate ──────────────────────────────
            Instruction::AndImm { sf, rd, rn, imm } => {
                let result = self.read_gpr(rn) & imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::OrrImm { sf, rd, rn, imm } => {
                let result = self.read_gpr(rn) | imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::EorImm { sf, rd, rn, imm } => {
                let result = self.read_gpr(rn) ^ imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AndsImm { sf, rd, rn, imm } => {
                let result = self.read_gpr(rn) & imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.set_nzcv_logic(result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Data processing register ───────────────────────
            Instruction::AddReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::SubReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AddsReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.set_nzcv_add(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::SubsReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.set_nzcv_sub(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AddExt {
                sf,
                rd,
                rn,
                rm,
                extend,
                amount,
            }
            | Instruction::SubExt {
                sf,
                rd,
                rn,
                rm,
                extend,
                amount,
            }
            | Instruction::AddsExt {
                sf,
                rd,
                rn,
                rm,
                extend,
                amount,
            }
            | Instruction::SubsExt {
                sf,
                rd,
                rn,
                rm,
                extend,
                amount,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = Self::extend_register(self.read_gpr(rm), extend)
                    .wrapping_shl(u32::from(amount));
                let width_mask = if sf { u64::MAX } else { 0xFFFF_FFFF };
                let a = a & width_mask;
                let b = b & width_mask;
                let subtract = matches!(
                    insn,
                    Instruction::SubExt { .. } | Instruction::SubsExt { .. }
                );
                let result = if subtract {
                    a.wrapping_sub(b)
                } else {
                    a.wrapping_add(b)
                };
                let result = if sf { result } else { Self::trunc32(result) };
                if matches!(
                    insn,
                    Instruction::AddsExt { .. } | Instruction::SubsExt { .. }
                ) {
                    if subtract {
                        self.set_nzcv_sub(a, b, result, sf);
                    } else {
                        self.set_nzcv_add(a, b, result, sf);
                    }
                }
                if matches!(
                    insn,
                    Instruction::AddsExt { .. } | Instruction::SubsExt { .. }
                ) {
                    self.write_gpr(rd, result);
                } else {
                    self.write_gpr_or_sp(rd, result);
                }
                self.pc += 4;
            }
            Instruction::AndReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) & Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::OrrReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) | Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::EorReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) ^ Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AndsReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) & Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.set_nzcv_logic(result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::BicReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let shifted = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = self.read_gpr(rn) & !shifted;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::OrnReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let shifted = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = self.read_gpr(rn) | !shifted;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::EonReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let shifted = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = self.read_gpr(rn) ^ !shifted;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::BicsReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let shifted = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = self.read_gpr(rn) & !shifted;
                let result = if sf { result } else { Self::trunc32(result) };
                self.set_nzcv_logic(result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AddCarry {
                sf,
                sub,
                set_flags,
                rd,
                rn,
                rm,
            } => {
                let carry_in = (self.pstate.nzcv >> 29) & 1 != 0;
                let a = self.read_gpr(rn);
                let b = if sub {
                    !self.read_gpr(rm)
                } else {
                    self.read_gpr(rm)
                };
                let b = if sf { b } else { b & 0xFFFF_FFFF };
                let a = if sf { a } else { a & 0xFFFF_FFFF };
                let sum = a.wrapping_add(b).wrapping_add(u64::from(carry_in));
                let result = if sf { sum } else { Self::trunc32(sum) };
                self.write_gpr(rd, result);
                if set_flags {
                    self.set_nzcv_add_carry(a, b, carry_in, result, sf);
                }
                self.pc += 4;
            }
            Instruction::Extr {
                sf,
                rd,
                rn,
                rm,
                imm6,
            } => {
                let rn_val = self.read_gpr(rn);
                let rm_val = self.read_gpr(rm);
                let result = if sf {
                    let lsb = u32::from(imm6 & 63);
                    if lsb == 0 {
                        rn_val
                    } else {
                        (rn_val << (64 - lsb)) | (rm_val >> lsb)
                    }
                } else {
                    let lsb = u32::from(imm6 & 31);
                    let rn32 = rn_val & 0xFFFF_FFFF;
                    let rm32 = rm_val & 0xFFFF_FFFF;
                    let v = if lsb == 0 {
                        rn32
                    } else {
                        (rn32 << (32 - lsb)) | (rm32 >> lsb)
                    };
                    v & 0xFFFF_FFFF
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Bitfield {
                sf,
                op,
                rd,
                rn,
                immr,
                imms,
            } => {
                let width = if sf { 64u32 } else { 32u32 };
                let width_mask = if sf { u64::MAX } else { 0xFFFF_FFFF };
                let r = u32::from(immr) & (width - 1);
                let s = u32::from(imms) & (width - 1);
                let rn_val = self.read_gpr(rn) & width_mask;
                let low_mask = |bits: u32| -> u64 {
                    if bits >= 64 {
                        u64::MAX
                    } else if bits == 0 {
                        0
                    } else {
                        (1u64 << bits) - 1
                    }
                };
                let (field_mask, field_val, sign_bit) = if s >= r {
                    let field_width = s - r + 1;
                    let mask = low_mask(field_width);
                    ((mask), (rn_val >> r) & mask, field_width - 1)
                } else {
                    let shift = width - r;
                    let field_width = s + 1;
                    let mask = (low_mask(field_width) << shift) & width_mask;
                    (
                        mask,
                        ((rn_val & low_mask(field_width)) << shift) & width_mask,
                        shift + s,
                    )
                };
                let result = match op {
                    BitfieldOp::Ubfm => field_val,
                    BitfieldOp::Sbfm => {
                        let pad = 64 - (sign_bit + 1);
                        ((((field_val << pad) as i64) >> pad) as u64) & width_mask
                    }
                    BitfieldOp::Bfm => {
                        let rd_val = self.read_gpr(rd) & width_mask;
                        ((rd_val & !field_mask) | (field_val & field_mask)) & width_mask
                    }
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::OneSource { op, sf, rd, rn } => {
                let mask = if sf { u64::MAX } else { 0xFFFF_FFFF };
                let v = self.read_gpr(rn) & mask;
                let result = match op {
                    OneSourceOp::Rbit => {
                        if sf {
                            v.reverse_bits()
                        } else {
                            u64::from((v as u32).reverse_bits())
                        }
                    }
                    OneSourceOp::Rev16 => {
                        if sf {
                            ((v & 0x00FF_00FF_00FF_00FF) << 8) | ((v >> 8) & 0x00FF_00FF_00FF_00FF)
                        } else {
                            let x = v as u32;
                            u64::from(((x & 0x00FF_00FF) << 8) | ((x >> 8) & 0x00FF_00FF))
                        }
                    }
                    OneSourceOp::Rev32 => {
                        if sf {
                            let lo = u64::from((v as u32).swap_bytes());
                            let hi = u64::from(((v >> 32) as u32).swap_bytes());
                            (hi << 32) | lo
                        } else {
                            u64::from((v as u32).swap_bytes())
                        }
                    }
                    OneSourceOp::Rev => {
                        if sf {
                            v.swap_bytes()
                        } else {
                            u64::from((v as u32).swap_bytes())
                        }
                    }
                    OneSourceOp::Clz => {
                        if sf {
                            u64::from(v.leading_zeros())
                        } else {
                            u64::from((v as u32).leading_zeros())
                        }
                    }
                    OneSourceOp::Cls => {
                        if sf {
                            let x = if (v >> 63) & 1 != 0 { !v } else { v };
                            u64::from(x.leading_zeros().saturating_sub(1))
                        } else {
                            let x32 = v as u32;
                            let x = if (x32 >> 31) & 1 != 0 { !x32 } else { x32 };
                            u64::from(x.leading_zeros().saturating_sub(1))
                        }
                    }
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Rorv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) & (width - 1);
                let result = if sf {
                    self.read_gpr(rn).rotate_right(shift)
                } else {
                    u64::from((self.read_gpr(rn) as u32).rotate_right(shift))
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Smaddl { rd, rn, rm, ra } => {
                let a = self.read_gpr(rn) as u32 as i32 as i64;
                let b = self.read_gpr(rm) as u32 as i32 as i64;
                let c = self.read_gpr(ra) as i64;
                self.write_gpr(rd, c.wrapping_add(a.wrapping_mul(b)) as u64);
                self.pc += 4;
            }
            Instruction::Smsubl { rd, rn, rm, ra } => {
                let a = self.read_gpr(rn) as u32 as i32 as i64;
                let b = self.read_gpr(rm) as u32 as i32 as i64;
                let c = self.read_gpr(ra) as i64;
                self.write_gpr(rd, c.wrapping_sub(a.wrapping_mul(b)) as u64);
                self.pc += 4;
            }
            Instruction::Umaddl { rd, rn, rm, ra } => {
                let a = u64::from(self.read_gpr(rn) as u32);
                let b = u64::from(self.read_gpr(rm) as u32);
                let c = self.read_gpr(ra);
                self.write_gpr(rd, c.wrapping_add(a.wrapping_mul(b)));
                self.pc += 4;
            }
            Instruction::Umsubl { rd, rn, rm, ra } => {
                let a = u64::from(self.read_gpr(rn) as u32);
                let b = u64::from(self.read_gpr(rm) as u32);
                let c = self.read_gpr(ra);
                self.write_gpr(rd, c.wrapping_sub(a.wrapping_mul(b)));
                self.pc += 4;
            }
            Instruction::Smulh { rd, rn, rm } => {
                let a = self.read_gpr(rn) as i64 as i128;
                let b = self.read_gpr(rm) as i64 as i128;
                self.write_gpr(rd, ((a * b) >> 64) as u64);
                self.pc += 4;
            }
            Instruction::Umulh { rd, rn, rm } => {
                let a = u128::from(self.read_gpr(rn));
                let b = u128::from(self.read_gpr(rm));
                self.write_gpr(rd, ((a * b) >> 64) as u64);
                self.pc += 4;
            }
            Instruction::CondSelect {
                sf,
                op,
                op2,
                cond,
                rd,
                rn,
                rm,
            } => {
                let result = if self.cond_holds(cond) {
                    self.read_gpr(rn)
                } else {
                    let rm_val = self.read_gpr(rm);
                    match (op, op2) {
                        (false, false) => rm_val,
                        (false, true) => rm_val.wrapping_add(1),
                        (true, false) => !rm_val,
                        (true, true) => rm_val.wrapping_neg(),
                    }
                };
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::CondCompare {
                sf,
                op,
                immediate,
                cond,
                rn,
                operand,
                nzcv,
            } => {
                if self.cond_holds(cond) {
                    let a = self.read_gpr(rn);
                    let b = if immediate {
                        u64::from(operand)
                    } else {
                        self.read_gpr(operand)
                    };
                    let a = if sf { a } else { Self::trunc32(a) };
                    let b = if sf { b } else { Self::trunc32(b) };
                    let result = if op {
                        a.wrapping_sub(b)
                    } else {
                        a.wrapping_add(b)
                    };
                    let result = if sf { result } else { Self::trunc32(result) };
                    if op {
                        self.set_nzcv_sub(a, b, result, sf);
                    } else {
                        self.set_nzcv_add(a, b, result, sf);
                    }
                } else {
                    self.pstate.nzcv = (u32::from(nzcv) & 0xF) << 28;
                }
                self.pc += 4;
            }
            // ── Multiply/Divide ────────────────────────────────
            Instruction::Madd { sf, rd, rn, rm, ra } => {
                let a = self.read_gpr(rn);
                let b = self.read_gpr(rm);
                let c = self.read_gpr(ra);
                let result = c.wrapping_add(a.wrapping_mul(b));
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Msub { sf, rd, rn, rm, ra } => {
                let a = self.read_gpr(rn);
                let b = self.read_gpr(rm);
                let c = self.read_gpr(ra);
                let result = c.wrapping_sub(a.wrapping_mul(b));
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Sdiv { sf, rd, rn, rm } => {
                let (a, b) = if sf {
                    (self.read_gpr(rn) as i64, self.read_gpr(rm) as i64)
                } else {
                    (
                        self.read_gpr(rn) as i32 as i64,
                        self.read_gpr(rm) as i32 as i64,
                    )
                };
                let result = if b == 0 {
                    0
                } else if a == i64::MIN && b == -1 {
                    a
                } else {
                    a.wrapping_div(b)
                };
                let result = if sf {
                    result as u64
                } else {
                    Self::trunc32(result as u64)
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Udiv { sf, rd, rn, rm } => {
                let (a, b) = if sf {
                    (self.read_gpr(rn), self.read_gpr(rm))
                } else {
                    (
                        self.read_gpr(rn) & 0xFFFF_FFFF,
                        self.read_gpr(rm) & 0xFFFF_FFFF,
                    )
                };
                let result = a.checked_div(b).unwrap_or(0);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Shifts ─────────────────────────────────────────
            Instruction::Lslv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) & (width - 1);
                let val = if sf {
                    self.read_gpr(rn)
                } else {
                    self.read_gpr(rn) & 0xFFFF_FFFF
                };
                let result = if sf {
                    val << shift
                } else {
                    Self::trunc32(val << shift)
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Lsrv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) & (width - 1);
                let val = if sf {
                    self.read_gpr(rn)
                } else {
                    self.read_gpr(rn) & 0xFFFF_FFFF
                };
                let result = val >> shift;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Asrv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) & (width - 1);
                let result = if sf {
                    ((self.read_gpr(rn) as i64) >> shift) as u64
                } else {
                    Self::trunc32(((self.read_gpr(rn) as i32) >> shift) as u64)
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Loads and stores ───────────────────────────────
            Instruction::LdrImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8 } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let Some(val) = self.try_load(mem, eff, size) else {
                    return;
                };
                let val = if !sf { Self::trunc32(val) } else { val };
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::StrImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8 } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                if !self.try_store(mem, eff, size, self.read_gpr(rt)) {
                    return;
                }
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrbImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let Some(val) = self.try_load(mem, eff, 1) else {
                    return;
                };
                self.write_gpr(rt, val & 0xFF);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::StrbImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                if !self.try_store(mem, eff, 1, self.read_gpr(rt) & 0xFF) {
                    return;
                }
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrhImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let Some(val) = self.try_load(mem, eff, 2) else {
                    return;
                };
                self.write_gpr(rt, val & 0xFFFF);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::StrhImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                if !self.try_store(mem, eff, 2, self.read_gpr(rt) & 0xFFFF) {
                    return;
                }
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrswImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let Some(raw) = self.try_load(mem, eff, 4) else {
                    return;
                };
                let val = raw as i32 as i64 as u64;
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrsbImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let base = self.read_gpr_or_sp(rn);
                let (eff, new_base) = match wb {
                    WriteBack::Pre => {
                        let addr = base.wrapping_add(offset as u64);
                        (addr, Some(addr))
                    }
                    WriteBack::Post => (base, Some(base.wrapping_add(offset as u64))),
                    WriteBack::None => (base.wrapping_add(offset as u64), None),
                };
                let Some(raw) = self.try_load(mem, eff, 1) else {
                    return;
                };
                self.write_gpr(rt, Self::signed_load_value(raw, 1, sf));
                if let Some(addr) = new_base {
                    self.write_gpr_or_sp(rn, addr);
                }
                self.pc += 4;
            }
            Instruction::LdrshImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let base = self.read_gpr_or_sp(rn);
                let (eff, new_base) = match wb {
                    WriteBack::Pre => {
                        let addr = base.wrapping_add(offset as u64);
                        (addr, Some(addr))
                    }
                    WriteBack::Post => (base, Some(base.wrapping_add(offset as u64))),
                    WriteBack::None => (base.wrapping_add(offset as u64), None),
                };
                let Some(raw) = self.try_load(mem, eff, 2) else {
                    return;
                };
                self.write_gpr(rt, Self::signed_load_value(raw, 2, sf));
                if let Some(addr) = new_base {
                    self.write_gpr_or_sp(rn, addr);
                }
                self.pc += 4;
            }
            Instruction::LoadStoreReg {
                kind,
                rt,
                rn,
                rm,
                extend,
                shift,
            } => {
                let base = self.read_gpr_or_sp(rn);
                let offset = Self::extend_register(self.read_gpr(rm), extend) << shift;
                let addr = base.wrapping_add(offset);
                if !self.exec_load_store_reg(mem, kind, rt, addr) {
                    return;
                }
                self.pc += 4;
            }
            Instruction::LdrLit { sf, rt, offset } => {
                let addr = self.pc.wrapping_add(offset as u64);
                let size = if sf { 8 } else { 4 };
                let Some(val) = self.try_load(mem, addr, size) else {
                    return;
                };
                let val = if sf { val } else { Self::trunc32(val) };
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Ldp {
                sf,
                rt,
                rt2,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8 } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let Some(v1) = self.try_load(mem, eff, size) else {
                    return;
                };
                let Some(v2) = self.try_load(mem, eff + size as u64, size) else {
                    return;
                };
                self.write_gpr(rt, if sf { v1 } else { v1 & 0xFFFF_FFFF });
                self.write_gpr(rt2, if sf { v2 } else { v2 & 0xFFFF_FFFF });
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::Stp {
                sf,
                rt,
                rt2,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8 } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                if !self.try_store(mem, eff, size, self.read_gpr(rt)) {
                    return;
                }
                if !self.try_store(mem, eff + size as u64, size, self.read_gpr(rt2)) {
                    return;
                }
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            // ── Load/store exclusive ───────────────────────────
            Instruction::Ldxr {
                size,
                rt,
                rn,
                acquire,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                match mem.exclusive_load(self, addr, size as usize, acquire) {
                    Ok(mut val) => {
                        if size < 8 {
                            val &= (1u64 << (size * 8)) - 1;
                        }
                        self.write_gpr(rt, val);
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Stxr {
                size,
                rs,
                rt,
                rn,
                release,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let value = self.read_gpr(rt);
                match mem.exclusive_store(self, addr, size as usize, value, release) {
                    Ok(success) => {
                        self.write_gpr(rs, u64::from(!success));
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Ldar { size, rt, rn } => {
                let addr = self.read_gpr_or_sp(rn);
                let Some(mut val) = self.try_load(mem, addr, size as usize) else {
                    return;
                };
                if size < 8 {
                    val &= (1u64 << (size * 8)) - 1;
                }
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Stlr { size, rt, rn } => {
                let addr = self.read_gpr_or_sp(rn);
                if !self.try_store(mem, addr, size as usize, self.read_gpr(rt)) {
                    return;
                }
                self.pc += 4;
            }
            // ── Branches ───────────────────────────────────────
            Instruction::B { offset } => {
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Bl { offset } => {
                self.x[30] = self.pc + 4;
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Br { rn } => {
                self.pc = self.read_gpr(rn);
            }
            Instruction::Blr { rn } => {
                let target = self.read_gpr(rn);
                self.x[30] = self.pc + 4;
                self.pc = target;
            }
            Instruction::Ret { rn } => {
                self.pc = self.read_gpr(rn);
            }
            Instruction::BCond { cond, offset } => {
                if self.cond_holds(cond) {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            Instruction::Cbz { sf, rt, offset } => {
                let val = if sf {
                    self.read_gpr(rt)
                } else {
                    self.read_gpr(rt) & 0xFFFF_FFFF
                };
                if val == 0 {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            Instruction::Cbnz { sf, rt, offset } => {
                let val = if sf {
                    self.read_gpr(rt)
                } else {
                    self.read_gpr(rt) & 0xFFFF_FFFF
                };
                if val != 0 {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            Instruction::TestBranch {
                is_64,
                nz,
                bit,
                rt,
                offset,
            } => {
                let value = if is_64 {
                    self.read_gpr(rt)
                } else {
                    self.read_gpr(rt) & 0xFFFF_FFFF
                };
                let set = (value >> bit) & 1 != 0;
                if set == nz {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            // ── Address generation ─────────────────────────────
            Instruction::Adr { rd, offset } => {
                self.write_gpr(rd, self.pc.wrapping_add(offset as u64));
                self.pc += 4;
            }
            Instruction::Adrp { rd, offset } => {
                let base = self.pc & !0xFFF;
                self.write_gpr(rd, base.wrapping_add(offset as u64));
                self.pc += 4;
            }
            // ── System ─────────────────────────────────────────
            Instruction::Svc { imm } => {
                self.take_svc(imm);
            }
            Instruction::Brk { imm } => {
                self.take_brk(imm);
            }
            Instruction::Mrs { rt, sysreg } => {
                if !self.known_sysreg(sysreg)
                    || !self.sysregs.access_allowed(sysreg, self.pstate.el, false)
                {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, true));
                    return;
                }
                let Some(val) = self.read_sysreg_value(mem, sysreg) else {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, true));
                    return;
                };
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Msr { rt, sysreg } => {
                if !self.known_sysreg(sysreg)
                    || !self.sysregs.access_allowed(sysreg, self.pstate.el, true)
                {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, false));
                    return;
                }
                let val = self.read_gpr(rt);
                if !self.write_sysreg_value(mem, sysreg, val) {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, false));
                    return;
                }
                self.pc += 4;
            }
            Instruction::Eret => {
                if self.pstate.el == ExceptionLevel::El0 {
                    self.take_undefined_instruction();
                    return;
                }
                let target = self.sysregs.elr_el1;
                if self.apply_eret_from_spsr() {
                    self.pc = target;
                } else {
                    self.take_undefined_instruction();
                }
            }
            Instruction::DaifSet { imm } => {
                self.pstate.daif |= u32::from(imm) << 6;
                self.pc += 4;
            }
            Instruction::DaifClr { imm } => {
                self.pstate.daif &= !(u32::from(imm) << 6);
                self.pc += 4;
            }
            Instruction::Barrier { kind } => {
                mem.barrier(self, kind);
                self.pc += 4;
            }
            Instruction::Clrex => {
                self.exclusive = None;
                self.pc += 4;
            }
            Instruction::Tlbi { crm, op2, rt } => {
                if self.pstate.el == ExceptionLevel::El0 {
                    self.take_undefined_instruction();
                    return;
                }
                let operand = self.read_gpr(rt);
                let asid = (operand >> 48) as u16;
                let va_field = (operand & 0x0000_0FFF_FFFF_FFFF) << 12;
                // The TLBI VA operand carries VA[55:12]; sign-extend bit 55
                // to recover the canonical 64-bit virtual address.
                let va = (((va_field << 8) as i64) >> 8) as u64;
                let op = match (crm, op2) {
                    (7 | 3, 0) | (7 | 3, 4) | (7 | 3, 6) => TlbInvalidation::All,
                    (7 | 3, 1) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: false,
                        last_level: false,
                    },
                    (7 | 3, 2) => TlbInvalidation::Asid(asid),
                    (7 | 3, 3) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: true,
                        last_level: false,
                    },
                    (7 | 3, 5) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: false,
                        last_level: true,
                    },
                    (7 | 3, 7) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: true,
                        last_level: true,
                    },
                    _ => TlbInvalidation::All,
                };
                mem.invalidate_tlb(self, op);
                self.pc += 4;
            }
            Instruction::Nop => {
                self.pc += 4;
            }
            Instruction::Wfi => match mem.wfi(self) {
                StepOutcome::Halt => self.halted = true,
                _ => self.pc += 4,
            },
            // ── Scalar floating point and Advanced SIMD ────────
            Instruction::Fp3 { op, dp, rd, rn, rm } => {
                let a = fp_read(&self.fp_simd, rn, dp);
                let b = fp_read(&self.fp_simd, rm, dp);
                let result = fp_binary(op, dp, a, b);
                fp_write(&mut self.fp_simd, rd, dp, result);
                self.pc += 4;
            }
            Instruction::FpFma {
                dp,
                rd,
                rn,
                rm,
                ra,
                negate,
                subtract,
            } => {
                let a = fp_read(&self.fp_simd, rn, dp);
                let b = fp_read(&self.fp_simd, rm, dp);
                let c = fp_read(&self.fp_simd, ra, dp);
                let result = fp_fma(dp, a, b, c, negate, subtract);
                fp_write(&mut self.fp_simd, rd, dp, result);
                self.pc += 4;
            }
            Instruction::Fp1 { op, dp, rd, rn } => {
                let a = fp_read(&self.fp_simd, rn, dp);
                let result = fp_unary(op, dp, a, self.fp_simd.fpcr);
                fp_write(&mut self.fp_simd, rd, dp, result);
                self.pc += 4;
            }
            Instruction::FpMovReg { dp, rd, rn } => {
                let bits = fp_read(&self.fp_simd, rn, dp);
                fp_write(&mut self.fp_simd, rd, dp, bits);
                self.pc += 4;
            }
            Instruction::FpMovImm { dp, rd, imm8 } => {
                let bits = fp_expand_imm(imm8, dp);
                fp_write(&mut self.fp_simd, rd, dp, bits);
                self.pc += 4;
            }
            Instruction::FpMovGpr { dp, to_fp, gpr, fp } => {
                if to_fp {
                    let value = self.read_gpr(gpr);
                    let bits = if dp { value } else { value & 0xFFFF_FFFF };
                    fp_write(&mut self.fp_simd, fp, dp, bits);
                } else {
                    let bits = fp_read(&self.fp_simd, fp, dp);
                    self.write_gpr(gpr, bits);
                }
                self.pc += 4;
            }
            Instruction::FpCvtPrecision { to_double, rd, rn } => {
                let source = fp_read(&self.fp_simd, rn, !to_double);
                let result = fp_cvt_precision(to_double, source);
                fp_write(&mut self.fp_simd, rd, to_double, result);
                self.pc += 4;
            }
            Instruction::FpCvtInt {
                dp,
                sf,
                unsigned,
                round,
                rd,
                rn,
            } => {
                let source = fp_read(&self.fp_simd, rn, dp);
                let result = fp_cvt_int(dp, source, sf, unsigned, round);
                self.write_gpr(rd, if sf { result } else { result & 0xFFFF_FFFF });
                self.pc += 4;
            }
            Instruction::FpCvtFp {
                dp,
                sf,
                unsigned,
                rd,
                rn,
            } => {
                let value = self.read_gpr(rn);
                let result = fp_cvt_from_int(dp, value, sf, unsigned);
                fp_write(&mut self.fp_simd, rd, dp, result);
                self.pc += 4;
            }
            Instruction::FpCompare {
                dp,
                rn,
                rm,
                to_zero,
                signal: _,
            } => {
                let a = fp_read(&self.fp_simd, rn, dp);
                let b = if to_zero {
                    0
                } else {
                    fp_read(&self.fp_simd, rm, dp)
                };
                self.pstate.nzcv = fp_compare(dp, a, b);
                self.pc += 4;
            }
            Instruction::FpCsel {
                dp,
                rd,
                rn,
                rm,
                cond,
            } => {
                let bits = if self.cond_holds(cond) {
                    fp_read(&self.fp_simd, rn, dp)
                } else {
                    fp_read(&self.fp_simd, rm, dp)
                };
                fp_write(&mut self.fp_simd, rd, dp, bits);
                self.pc += 4;
            }
            Instruction::FpLdr {
                bytes,
                rt,
                rn,
                offset,
                wb,
            } => {
                let (addr, updated) = self.effective_address(rn, offset, wb);
                let Some(low_high) = self.fp_read_mem(mem, addr, bytes) else {
                    return;
                };
                self.fp_simd.v[rt as usize] = low_high;
                if let Some(value) = updated {
                    self.write_gpr_or_sp(rn, value);
                }
                self.pc += 4;
            }
            Instruction::FpStr {
                bytes,
                rt,
                rn,
                offset,
                wb,
            } => {
                let (addr, updated) = self.effective_address(rn, offset, wb);
                if !self.fp_write_mem(mem, addr, bytes, rt) {
                    return;
                }
                if let Some(value) = updated {
                    self.write_gpr_or_sp(rn, value);
                }
                self.pc += 4;
            }
            Instruction::FpLdp {
                bytes,
                rt,
                rt2,
                rn,
                offset,
                wb,
            } => {
                let (addr, updated) = self.effective_address(rn, offset, wb);
                let Some(first) = self.fp_read_mem(mem, addr, bytes) else {
                    return;
                };
                let Some(second) =
                    self.fp_read_mem(mem, addr.wrapping_add(u64::from(bytes)), bytes)
                else {
                    return;
                };
                self.fp_simd.v[rt as usize] = first;
                self.fp_simd.v[rt2 as usize] = second;
                if let Some(value) = updated {
                    self.write_gpr_or_sp(rn, value);
                }
                self.pc += 4;
            }
            Instruction::FpStp {
                bytes,
                rt,
                rt2,
                rn,
                offset,
                wb,
            } => {
                let (addr, updated) = self.effective_address(rn, offset, wb);
                if !self.fp_write_mem(mem, addr, bytes, rt) {
                    return;
                }
                if !self.fp_write_mem(mem, addr.wrapping_add(u64::from(bytes)), bytes, rt2) {
                    return;
                }
                if let Some(value) = updated {
                    self.write_gpr_or_sp(rn, value);
                }
                self.pc += 4;
            }
            Instruction::VecBin {
                op,
                size,
                q,
                rd,
                rn,
                rm,
            } => {
                let accum = vec_bits(&self.fp_simd, rd);
                let a = vec_bits(&self.fp_simd, rn);
                let b = vec_bits(&self.fp_simd, rm);
                let result = vec_bin(&self.fp_simd, op, size, q, accum, a, b);
                set_vec_bits(&mut self.fp_simd, rd, result);
                self.pc += 4;
            }
            Instruction::VecMovi {
                q,
                rd,
                imm8,
                cmode,
                op,
            } => {
                let Some((bits, _)) = vec_movi(q, imm8, cmode, op) else {
                    self.take_undefined_instruction();
                    return;
                };
                set_vec_bits(&mut self.fp_simd, rd, bits);
                self.pc += 4;
            }
            Instruction::VecDupElement {
                q,
                rd,
                rn,
                size,
                lane,
            } => {
                let bits = dup_element(&self.fp_simd, q, rn, size, lane);
                set_vec_bits(&mut self.fp_simd, rd, bits);
                self.pc += 4;
            }
            Instruction::VecDupGeneral { q, rd, rn, size } => {
                let raw = self.read_gpr(rn);
                let value = if size == 3 { raw } else { raw & 0xFFFF_FFFF };
                let bits = dup_general(q, value, size);
                set_vec_bits(&mut self.fp_simd, rd, bits);
                self.pc += 4;
            }
            Instruction::NeonLd1 {
                q,
                rt,
                size: _,
                rn,
                post,
                post_rm,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let bytes = if q { 16 } else { 8 };
                let Some(low_high) = self.fp_read_mem(mem, addr, bytes) else {
                    return;
                };
                self.fp_simd.v[rt as usize] = low_high;
                if post {
                    let offset = if post_rm == 31 {
                        u64::from(bytes)
                    } else {
                        self.read_gpr_or_sp(post_rm)
                    };
                    self.write_gpr_or_sp(rn, addr.wrapping_add(offset));
                }
                self.pc += 4;
            }
            Instruction::NeonSt1 {
                q,
                rt,
                size: _,
                rn,
                post,
                post_rm,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let bytes = if q { 16 } else { 8 };
                if !self.fp_write_mem(mem, addr, bytes, rt) {
                    return;
                }
                if post {
                    let offset = if post_rm == 31 {
                        u64::from(bytes)
                    } else {
                        self.read_gpr_or_sp(post_rm)
                    };
                    self.write_gpr_or_sp(rn, addr.wrapping_add(offset));
                }
                self.pc += 4;
            }
            // ── LSE atomics ────────────────────────────────────
            Instruction::Atomic {
                size,
                acquire,
                release,
                rs,
                op,
                rn,
                rt,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let operand = self.read_gpr(rs);
                match mem.atomic_rmw(self, addr, usize::from(size), operand, op) {
                    Ok(old) => {
                        if acquire || release {
                            mem.barrier(self, BarrierKind::Dmb);
                        }
                        self.write_gpr(rt, old);
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Cas {
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let expected = self.read_gpr(rs);
                let new = self.read_gpr(rt);
                match mem.compare_and_swap(self, addr, usize::from(size), expected, new) {
                    Ok(old) => {
                        if acquire || release {
                            mem.barrier(self, BarrierKind::Dmb);
                        }
                        self.write_gpr(rs, old);
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Ldapr { size, rt, rn } => {
                let addr = self.read_gpr_or_sp(rn);
                let Some(value) = self.try_load(mem, addr, usize::from(size)) else {
                    return;
                };
                let mask = crate::isa::atomic::size_mask(size);
                mem.barrier(self, BarrierKind::Dmb);
                self.write_gpr(rt, value & mask);
                self.pc += 4;
            }
            // ── Cache maintenance ──────────────────────────────
            Instruction::CacheOp { op1, crm, op2, rt } => {
                if op1 == 3 && crm == 4 && op2 == 1 {
                    // DC ZVA: zero the 64-byte cache line containing Xt.
                    let va = self.read_gpr(rt);
                    if va & 63 != 0 {
                        self.take_access_fault(AccessFault::alignment(AccessType::Store, va));
                        return;
                    }
                    let base = va & !63;
                    for offset in (0..64u64).step_by(8) {
                        if !self.try_store(mem, base + offset, 8, 0) {
                            return;
                        }
                    }
                } else if crm == 5 || crm == 1 {
                    let va = if op2 == 1 {
                        Some(self.read_gpr(rt))
                    } else {
                        None
                    };
                    mem.invalidate_icache(self, va);
                }
                self.pc += 4;
            }
            Instruction::Unknown(_) => {
                self.take_undefined_instruction();
            }
        }
    }
}

#[allow(dead_code)]
fn _assert_barrier(_: BarrierKind) {}
