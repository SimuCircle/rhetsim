//! Scalar floating-point and Advanced SIMD execution.

use super::*;

impl ArchState {
    pub(super) fn execute_fp_simd(&mut self, mem: &mut dyn MemoryOps, insn: Instruction) -> bool {
        match insn {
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
                    return true;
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
                    return true;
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
                    return true;
                };
                let Some(second) =
                    self.fp_read_mem(mem, addr.wrapping_add(u64::from(bytes)), bytes)
                else {
                    return true;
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
                    return true;
                }
                if !self.fp_write_mem(mem, addr.wrapping_add(u64::from(bytes)), bytes, rt2) {
                    return true;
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
                let result = vec_bin(op, size, q, accum, a, b);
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
                    return true;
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
                    return true;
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
                    return true;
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

            _ => return false,
        }
        true
    }
}
