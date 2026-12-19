//! AArch64 instruction execution semantics.

use crate::isa::decode::{Cond, Instruction, ShiftType, WriteBack};
use crate::isa::sysreg::{
    SYSREG_DAIF, SYSREG_ELR_EL1, SYSREG_ICC_BPR1, SYSREG_ICC_EOIR1, SYSREG_ICC_IAR1,
    SYSREG_ICC_IGRPEN1, SYSREG_ICC_PMR, SYSREG_NZCV, SYSREG_SPSR_EL1, SYSREG_VBAR_EL1,
};
use crate::machine::state::ArmCpu;

impl ArmCpu {
    fn apply_shift(val: u64, shift: ShiftType, amount: u8, width: u32) -> u64 {
        let amount = amount as u32 % width;
        match shift {
            ShiftType::Lsl => val << amount,
            ShiftType::Lsr => val >> amount,
            ShiftType::Asr => ((val as i64) >> amount) as u64,
            ShiftType::Ror => val.rotate_right(amount),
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
        self.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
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
        self.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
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
        self.nzcv = ((n << 3 | z << 2) << 28) as u32;
    }

    fn cond_holds(&self, cond: Cond) -> bool {
        let n = (self.nzcv >> 31) & 1 != 0;
        let z = (self.nzcv >> 30) & 1 != 0;
        let c = (self.nzcv >> 29) & 1 != 0;
        let v = (self.nzcv >> 28) & 1 != 0;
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

    pub(crate) fn execute(&mut self, insn: Instruction) {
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
            Instruction::MovK { sf: _, rd, imm, hw } => {
                let shift = hw as u64 * 16;
                let mask = 0xFFFFu64 << shift;
                let old = self.read_gpr(rd);
                let val = (old & !mask) | ((imm as u64) << shift);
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
                let result = self.read_gpr_or_sp(rn) & imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::OrrImm { sf, rd, rn, imm } => {
                let result = self.read_gpr_or_sp(rn) | imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::EorImm { sf, rd, rn, imm } => {
                let result = self.read_gpr_or_sp(rn) ^ imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr_or_sp(rd, result);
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
                let shift = (self.read_gpr(rm) as u32) % width;
                let result = self.read_gpr(rn) << shift;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Lsrv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) % width;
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
                let shift = (self.read_gpr(rm) as u32) % width;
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
                let val = self.mem_read(
                    addr.wrapping_add(if wb == WriteBack::None {
                        offset as u64
                    } else {
                        0
                    }),
                    size,
                );
                let val = if !sf { val & 0xFFFF_FFFF } else { val };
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
                let val = self.read_gpr(rt);
                self.mem_write(
                    addr.wrapping_add(if wb == WriteBack::None {
                        offset as u64
                    } else {
                        0
                    }),
                    size,
                    val,
                );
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
                let val = self.mem_read(eff, 1) & 0xFF;
                self.write_gpr(rt, val);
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
                self.mem_write(eff, 1, self.read_gpr(rt) & 0xFF);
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
                let val = self.mem_read(eff, 2) & 0xFFFF;
                self.write_gpr(rt, val);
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
                self.mem_write(eff, 2, self.read_gpr(rt) & 0xFFFF);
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
                let val = self.mem_read(eff, 4) as i32 as i64 as u64;
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrLit { sf, rt, offset } => {
                let addr = self.pc.wrapping_add(offset as u64);
                let size = if sf { 8 } else { 4 };
                let val = self.mem_read(addr, size);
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
                let size = if sf { 8usize } else { 4 };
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
                let v1 = self.mem_read(eff, size);
                let v2 = self.mem_read(eff + size as u64, size);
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
                let size = if sf { 8usize } else { 4 };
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
                self.mem_write(eff, size, self.read_gpr(rt));
                self.mem_write(eff + size as u64, size, self.read_gpr(rt2));
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            // ── Branches ───────────────────────────────────────
            Instruction::B { offset } => {
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Bl { offset } => {
                self.regs[30] = self.pc + 4; // X30 = LR
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Br { rn } => {
                self.pc = self.read_gpr(rn);
            }
            Instruction::Blr { rn } => {
                let target = self.read_gpr(rn);
                self.regs[30] = self.pc + 4;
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
            Instruction::Svc { .. } => {
                self.halted = true;
            }
            Instruction::Mrs { rt, sysreg } => {
                let val = match sysreg {
                    SYSREG_NZCV => self.nzcv as u64,
                    SYSREG_DAIF => self.daif as u64,
                    SYSREG_VBAR_EL1 => self.vbar_el1,
                    SYSREG_ELR_EL1 => self.elr_el1,
                    SYSREG_SPSR_EL1 => self.spsr_el1,
                    SYSREG_ICC_IAR1 | SYSREG_ICC_PMR | SYSREG_ICC_BPR1 | SYSREG_ICC_IGRPEN1 => {
                        self.read_icc_reg(sysreg)
                    }
                    _ => 0,
                };
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Msr { rt, sysreg } => {
                let val = self.read_gpr(rt);
                match sysreg {
                    SYSREG_NZCV => self.nzcv = (val as u32) & 0xF000_0000,
                    SYSREG_DAIF => self.daif = (val as u32) & 0x3C0,
                    SYSREG_VBAR_EL1 => self.vbar_el1 = val,
                    SYSREG_ELR_EL1 => self.elr_el1 = val,
                    SYSREG_SPSR_EL1 => self.spsr_el1 = val,
                    SYSREG_ICC_PMR | SYSREG_ICC_EOIR1 | SYSREG_ICC_BPR1 | SYSREG_ICC_IGRPEN1 => {
                        self.write_icc_reg(sysreg, val);
                    }
                    _ => {}
                }
                self.pc += 4;
            }
            Instruction::Eret => {
                self.pc = self.elr_el1;
                self.nzcv = (self.spsr_el1 as u32) & 0xF000_0000;
                self.daif = (self.spsr_el1 as u32) & 0x3C0;
            }
            Instruction::Nop => {
                self.pc += 4;
            }
            Instruction::Wfi => {
                self.pc += 4;
            }
            Instruction::Unknown(_) => {
                self.halted = true;
            }
        }
    }
}
