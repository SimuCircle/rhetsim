//! Integer data-processing, multiply/divide, and shift execution.

use super::*;

impl ArchState {
    pub(super) fn execute_integer(&mut self, _mem: &mut dyn MemoryOps, insn: Instruction) -> bool {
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

            _ => return false,
        }
        true
    }
}
