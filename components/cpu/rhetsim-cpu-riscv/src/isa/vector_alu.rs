//! Vector integer ALU instruction execution.

use super::*;

impl ArchState {
    /// True when the vector ALU encoding is implemented.
    ///
    /// Unlike the old per-lane `_ =>` trap, this rejects every unsupported
    /// operand class and selector before the loop, so an unknown encoding
    /// always traps regardless of `vl` or the mask.
    pub(crate) fn alu_encoding_supported(funct3: u8, funct6: u32, vm: u32, rs1: u8) -> bool {
        match funct6 {
            // Integer add and reductions; vredand has no elementwise form.
            0x00 => matches!(funct3, 0 | 2 | 3 | 4),
            0x01 => funct3 == 2,
            0x02 => matches!(funct3, 0 | 2 | 4),
            0x03 => matches!(funct3, 2..=4),
            0x04..=0x07 => matches!(funct3, 0 | 2 | 3 | 4),
            // vaaddu shares the vand/vor/vxor group but has no logic form;
            // funct3 2/6 select the fixed-point average forms.
            0x08 => matches!(funct3, 2 | 6),
            0x09..=0x0B => matches!(funct3, 0 | 2 | 3 | 4 | 6),
            // vmv.x.s/vcpop/vfirst (vs1 selector) and vmv.s.x.
            0x10 => match funct3 {
                2 => vm == 1 && matches!(rs1, 0 | 16 | 17),
                6 => vm == 1,
                _ => false,
            },
            // vrgather.vv/vx/vi (maskable); vrgatherei16.vv is funct3 0 on
            // 0x0E. All slide forms are maskable.
            0x0C => matches!(funct3, 0 | 3 | 4),
            0x0E => matches!(funct3, 0 | 3 | 4 | 6),
            0x0F => matches!(funct3, 3 | 4 | 6),
            // vid.v and viota.m.
            0x14 => funct3 == 2 && ((rs1 == 17 && vm == 1) || rs1 == 16),
            // Widening zero/sign extension; vs1 selects factor and sign.
            0x12 => funct3 == 2 && vm == 1 && matches!(rs1, 2..=7),
            // vmerge.vv/vx/vi (vm=0) and vmv.v.v/vx/vi (vm=1).
            0x17 => matches!(funct3, 0 | 3 | 4),
            // Mask logic (vm=1) and integer comparisons.
            0x18..=0x1F => match funct3 {
                2 => vm == 1,
                0 | 3 | 4 => true,
                _ => false,
            },
            // Integer division/remainder (vv/vx).
            0x20..=0x23 => matches!(funct3, 2 | 6),
            // vmulhu/vmulhsu are OPMVV/OPMVX only. vsll shares funct6 0x25
            // with vmul, and supports vv/vi/vx in addition to the multiply
            // forms. funct6 0x27 also holds vmvNr.v with funct3 3 and the
            // N-1 selector in vs1.
            0x24 | 0x26 => matches!(funct3, 2 | 6),
            0x25 => matches!(funct3, 0 | 2 | 3 | 4 | 6),
            0x27 => {
                matches!(funct3, 2 | 6) || (funct3 == 3 && vm == 1 && matches!(rs1, 0 | 1 | 3 | 7))
            }
            0x28 | 0x29 => matches!(funct3, 0 | 3 | 4),
            // vssrl/vssra (vv/vx/vi).
            0x2A | 0x2B => matches!(funct3, 0 | 3 | 4),
            // vnsrl/vnsra/vnclipu/vnclip (.wv/.wx/.wi). vncvt.x.x.w is the
            // vnsrl.wx alias with vs1=0 and needs no special case.
            0x2C..=0x2F => matches!(funct3, 0 | 3 | 4),
            // Widening integer add/sub/mul/macc (vv/vx and .wv/.wx).
            // vwmaccus has only the .vx form (0x3E funct3=6); 0x39 is
            // reserved; 0x3A is vwmulsu (signed vs2 x unsigned vs1).
            0x30..=0x38 | 0x3A..=0x3D | 0x3F => matches!(funct3, 2 | 6),
            0x3E => funct3 == 6,
            0x39 => false,
            _ => false,
        }
    }
    pub(crate) fn vector_alu(&mut self, raw: u32, funct3: u8, vd: u8, vs2: u8, rs1: u8) -> bool {
        let (sew, lmul_num, lmul_den, vlmax) = match self.vector_config() {
            Some(cfg) => cfg,
            None => {
                self.illegal_insn();
                return false;
            }
        };
        // Vector ALU instructions cannot be restarted: only loads and stores
        // support a non-zero vstart. This matches Spike's
        // require_vector(true) for ALU, including the FP forms.
        if self.csr.vstart != 0 {
            self.illegal_insn();
            return false;
        }
        let funct6 = (raw >> 26) & 0x3F;
        let vm = (raw >> 25) & 1;
        // OPFVV/OPFVF have their own decoder, encoding gate and SEW rules.
        if matches!(funct3, 1 | 5) {
            return self.vector_fp(super::vector_fp::VectorFpOp {
                raw,
                funct3,
                vd,
                vs2,
                rs1,
                sew,
                lmul_num,
                lmul_den,
            });
        }
        if !Self::alu_encoding_supported(funct3, funct6, vm, rs1) {
            self.illegal_insn();
            return false;
        }
        // Same-width operands use EMUL = LMUL; gather/slide alignment checks
        // below rely on this group size.
        let lmul_emul = Emul::new(sew, sew, lmul_num, lmul_den);
        let lmul_regs = lmul_emul.regs();
        let vl = self.csr.vl;
        let start = self.csr.vstart.min(vl);
        let bits = sew * 8;
        let mask = if bits >= 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        let sign = 1u64 << (bits - 1);
        let sext = |v: u64| -> i64 {
            let v = v & mask;
            if v & sign != 0 {
                (v | !mask) as i64
            } else {
                v as i64
            }
        };
        let shamt_mask = bits - 1;

        // Operand modes: OPIVV 000, OPIVX 100, OPIVI 011, OPMVV 010, OPMVX 110.
        let scalar_imm = funct3 == 3;
        let scalar_op = funct3 == 4 || funct3 == 6;
        // 5-bit signed immediate for VI forms.
        let imm5 = ((((raw >> 15) & 0x1F) as i64) << 59) >> 59;
        let xval = if scalar_imm {
            imm5 as u64
        } else if scalar_op {
            self.regs[rs1 as usize]
        } else {
            0
        };

        // OPMVV/OPMVX funct6 0x10: vmv.x.s / vcpop.m / vfirst.m / vmv.s.x.
        // For OPMVV (funct3 2), the vs1 field selects the reduction:
        // 0 = vmv.x.s, 16 = vcpop.m, 17 = vfirst.m.
        if funct6 == 0x10 && (funct3 == 2 || funct3 == 6) {
            if funct3 == 6 {
                // vmv.s.x vd, rs1
                self.vreg_write_elem(vd, 0, sew, xval);
            } else {
                match rs1 {
                    0 => {
                        // vmv.x.s rd, vs2
                        let val = self.vreg_read_elem(vs2, 0, sew);
                        let val = if bits < 64 {
                            let s = sext(val);
                            s as u64
                        } else {
                            val
                        };
                        self.set_rd(vd, val);
                    }
                    16 => {
                        // vcpop.m rd, vs2
                        let count = (start..vl).filter(|&i| self.vreg_mask_bit(vs2, i)).count();
                        self.set_rd(vd, count as u64);
                    }
                    17 => {
                        // vfirst.m rd, vs2
                        let first = (start..vl).find(|&i| self.vreg_mask_bit(vs2, i));
                        self.set_rd(vd, first.unwrap_or(u64::MAX));
                    }
                    _ => {
                        self.illegal_insn();
                        return false;
                    }
                }
            }
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // OPMVV mask-register logic (funct6 0x18..=0x1F): operands and result
        // are mask bit vectors, not element vectors.
        if funct3 == 2 && (0x18..=0x1F).contains(&funct6) {
            if vm == 0 {
                self.illegal_insn();
                return false;
            }
            for i in start..vl {
                let a = self.vreg_mask_bit(vs2, i);
                let b = self.vreg_mask_bit(rs1, i);
                let r = match funct6 {
                    0x18 => a && !b,   // vmandn.mm
                    0x19 => a && b,    // vmand.mm
                    0x1A => a || b,    // vmor.mm
                    0x1B => a != b,    // vmxor.mm
                    0x1C => a || !b,   // vmorn.mm
                    0x1D => !(a && b), // vmnand.mm
                    0x1E => !(a || b), // vmnor.mm
                    _ => a == b,       // vmxnor.mm
                };
                if r {
                    self.vmask_set(vd, i);
                } else {
                    self.vmask_clear(vd, i);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vmv1r.v .. vmv8r.v: whole-register group move; the vs1 field
        // encodes N-1 (0/1/3/7 for 1/2/4/8 registers).
        if funct3 == 3 && funct6 == 0x27 {
            let registers = rs1 as u64 + 1;
            if !matches!(registers, 1 | 2 | 4 | 8) {
                self.illegal_insn();
                return false;
            }
            for k in 0..registers {
                let src = ((vs2 as u64 + k) % 32) as u8;
                let dst = ((vd as u64 + k) % 32) as u8;
                for b in 0..Self::VREG_BYTES as usize {
                    let value = self.vreg_read_byte(src, b);
                    self.vreg_write_byte(dst, b, value);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Fixed-point averaging (vaaddu/vaadd/vasubu/vasub): the operands
        // are widened to 128 bits, rounded by VXRM at shift 1 and shifted
        // back; the low SEW bits of the 128-bit result are written, exactly
        // as Spike's INT_ROUNDING implementation does.
        if (0x08..=0x0B).contains(&funct6) && matches!(funct3, 2 | 6) {
            let unsigned = matches!(funct6, 0x08 | 0x0A);
            let subtract = matches!(funct6, 0x0A | 0x0B);
            let vxrm = self.vxrm();
            let to_bits = |value: u64| -> u128 {
                if unsigned {
                    u128::from(value & mask)
                } else {
                    sext(value) as i128 as u128
                }
            };
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let a = to_bits(self.vreg_read_elem(vs2, i, sew));
                let b = if funct3 == 6 {
                    to_bits(self.regs[rs1 as usize])
                } else {
                    to_bits(self.vreg_read_elem(rs1, i, sew))
                };
                let sum = if subtract {
                    a.wrapping_sub(b)
                } else {
                    a.wrapping_add(b)
                };
                let result = (Self::round_u128(sum, 1, vxrm) >> 1) as u64;
                self.vreg_write_elem(vd, i, sew, result & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Fixed-point scaling shifts (vssrl/vssra): right shift with VXRM
        // rounding. The shift amount is masked to log2(SEW) bits for
        // vv/vx/vi forms, and the immediate is the zero-extended 5-bit field.
        if matches!(funct6, 0x2A | 0x2B) && matches!(funct3, 0 | 3 | 4) {
            let signed = funct6 == 0x2B;
            let vxrm = self.vxrm();
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let shift_raw = if funct3 == 0 {
                    self.vreg_read_elem(rs1, i, sew)
                } else if funct3 == 4 {
                    self.regs[rs1 as usize]
                } else {
                    u64::from((raw >> 15) & 0x1F)
                };
                let shift = (shift_raw & shamt_mask) as u32;
                let value = self.vreg_read_elem(vs2, i, sew);
                let result = if signed {
                    (Self::round_i128(sext(value) as i128, shift, vxrm) >> shift) as u64
                } else {
                    (Self::round_u128((value & mask) as u128, shift, vxrm) >> shift) as u64
                };
                self.vreg_write_elem(vd, i, sew, result & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Narrowing shifts and clips (vnsrl/vnsra/vnclipu/vnclip). The
        // 2*SEW-bit source is read at EEW=2*SEW; with ELEN=64 that caps SEW
        // at 32, and the EMUL=2*LMUL group must stay within 8 registers.
        // vnsrl/vnsra truncate; vnclip/u round by VXRM and saturate, setting
        // VXSAT. vncvt.x.x.w is the vnsrl.wx alias with vs1=0.
        if (0x2C..=0x2F).contains(&funct6) && matches!(funct3, 0 | 3 | 4) {
            let wide = sew * 2;
            let wide_bits = bits * 2;
            if wide_bits > 64 || lmul_num * 2 > lmul_den * 8 {
                self.illegal_insn();
                return false;
            }
            let wide_mask = if wide_bits >= 64 {
                u64::MAX
            } else {
                (1u64 << wide_bits) - 1
            };
            let wide_shamt = wide_bits - 1;
            let vxrm = self.vxrm();
            let signed_clip = funct6 == 0x2F;
            let unsigned_clip = funct6 == 0x2E;
            let arithmetic = funct6 == 0x2D || funct6 == 0x2F;
            let ext_wide = |value: u64| -> i128 {
                let value = value & wide_mask;
                if wide_bits >= 64 {
                    i128::from(value as i64)
                } else if value & (1u64 << (wide_bits - 1)) != 0 {
                    i128::from((value | !wide_mask) as i64)
                } else {
                    i128::from(value)
                }
            };
            let signed_max = (1i128 << (bits - 1)) - 1;
            let signed_min = -(1i128 << (bits - 1));
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let shift_raw = if funct3 == 0 {
                    self.vreg_read_elem(rs1, i, sew)
                } else if funct3 == 4 {
                    self.regs[rs1 as usize]
                } else {
                    u64::from((raw >> 15) & 0x1F)
                };
                let shift = (shift_raw & wide_shamt) as u32;
                let src = self.vreg_read_elem(vs2, i, wide) & wide_mask;
                let result = if signed_clip {
                    let rounded = Self::round_i128(ext_wide(src), shift, vxrm) >> shift;
                    if rounded > signed_max {
                        self.set_vxsat();
                        signed_max as u64
                    } else if rounded < signed_min {
                        self.set_vxsat();
                        signed_min as u64
                    } else {
                        rounded as u64
                    }
                } else if unsigned_clip {
                    let rounded = Self::round_u128(u128::from(src), shift, vxrm) >> shift;
                    if rounded > u128::from(mask) {
                        self.set_vxsat();
                        mask
                    } else {
                        rounded as u64
                    }
                } else if arithmetic {
                    (ext_wide(src) >> shift) as u64
                } else {
                    src >> shift
                };
                self.vreg_write_elem(vd, i, sew, result & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Widening zero/sign extension (vf2/vf4/vf8): the source EEW is
        // SEW/factor and the destination keeps SEW.
        if funct6 == 0x12 && funct3 == 2 {
            let (factor, signed) = match rs1 {
                2 => (8u64, false),
                3 => (8, true),
                4 => (4, false),
                5 => (4, true),
                6 => (2, false),
                _ => (2, true),
            };
            let src_bits = bits / factor;
            if src_bits < 8 {
                self.illegal_insn();
                return false;
            }
            let src_mask = (1u64 << src_bits) - 1;
            let src_sign = 1u64 << (src_bits - 1);
            for i in start..vl {
                if vm != 0 || self.vmask_bit(i) {
                    let raw = self.vreg_read_elem(vs2, i, sew / factor) & src_mask;
                    let value = if signed && raw & src_sign != 0 {
                        raw | !src_mask
                    } else {
                        raw
                    };
                    self.vreg_write_elem(vd, i, sew, value & mask);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vrgather.vv/vx/vi: vd[i] = vs2[index], zero outside VLMAX. The
        // destination may not overlap the data or (for .vv) the index
        // group; masked-off lanes stay undisturbed.
        if funct6 == 0x0C {
            if (vm == 0 && vd == 0)
                || !lmul_emul.aligned(vd)
                || !lmul_emul.aligned(vs2)
                || vd == vs2
            {
                self.illegal_insn();
                return false;
            }
            if funct3 == 0 && (vd == rs1 || !lmul_emul.aligned(rs1)) {
                self.illegal_insn();
                return false;
            }
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let index = if funct3 == 0 {
                    self.vreg_read_elem(rs1, i, sew)
                } else if funct3 == 4 {
                    self.regs[rs1 as usize]
                } else {
                    u64::from((raw >> 15) & 0x1F)
                };
                let value = if index < vlmax {
                    self.vreg_read_elem(vs2, index, sew)
                } else {
                    0
                };
                self.vreg_write_elem(vd, i, sew, value & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vrgatherei16.vv: the index is always 16 bits, independent of SEW.
        // Its index group has EMUL = (16/SEW)*LMUL and must not overlap the
        // destination group.
        if funct6 == 0x0E && funct3 == 0 {
            let index_emul = Emul::new(2, sew, lmul_num, lmul_den);
            if !index_emul.legal()
                || (vm == 0 && vd == 0)
                || vd == vs2
                || !lmul_emul.aligned(vd)
                || !lmul_emul.aligned(vs2)
                || !index_emul.aligned(rs1)
                || groups_overlap(u64::from(vd), lmul_regs, u64::from(rs1), index_emul.regs())
            {
                self.illegal_insn();
                return false;
            }
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let index = self.vreg_read_elem(rs1, i, 2);
                let value = if index < vlmax {
                    self.vreg_read_elem(vs2, index, sew)
                } else {
                    0
                };
                self.vreg_write_elem(vd, i, sew, value & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vslide1up.vx / vslide1down.vx: the scalar enters at the boundary,
        // truncated to SEW. slide1up requires distinct vd/vs2 groups;
        // slide1down may alias. Masked-off lanes stay undisturbed.
        if (funct6 == 0x0E || funct6 == 0x0F) && funct3 == 6 {
            if (vm == 0 && vd == 0)
                || !lmul_emul.aligned(vd)
                || !lmul_emul.aligned(vs2)
                || (funct6 == 0x0E && vd == vs2)
            {
                self.illegal_insn();
                return false;
            }
            let scalar = self.regs[rs1 as usize] & mask;
            if funct6 == 0x0E {
                for i in (start..vl).rev() {
                    if vm == 0 && !self.vmask_bit(i) {
                        continue;
                    }
                    let value = if i == 0 {
                        scalar
                    } else {
                        self.vreg_read_elem(vs2, i - 1, sew)
                    };
                    self.vreg_write_elem(vd, i, sew, value & mask);
                }
            } else {
                for i in start..vl {
                    if vm == 0 && !self.vmask_bit(i) {
                        continue;
                    }
                    let value = if i + 1 == vl {
                        scalar
                    } else {
                        self.vreg_read_elem(vs2, i + 1, sew)
                    };
                    self.vreg_write_elem(vd, i, sew, value & mask);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vslideup/vslidedown: slideup requires distinct vd/vs2 groups,
        // slidedown may alias. Masked-off lanes stay undisturbed.
        if funct6 == 0x0E || funct6 == 0x0F {
            if (vm == 0 && vd == 0)
                || !lmul_emul.aligned(vd)
                || !lmul_emul.aligned(vs2)
                || (funct6 == 0x0E && vd == vs2)
            {
                self.illegal_insn();
                return false;
            }
            let offset = if funct3 == 4 {
                self.regs[rs1 as usize]
            } else {
                u64::from((raw >> 15) & 0x1F)
            };
            if funct6 == 0x0E {
                // High to low keeps the source reads ahead of a shallow
                // sliding window; active lanes below the offset are kept.
                for i in (start..vl).rev() {
                    if (vm == 0 && !self.vmask_bit(i)) || i < offset {
                        continue;
                    }
                    let src = i - offset;
                    if src < vlmax {
                        let value = self.vreg_read_elem(vs2, src, sew);
                        self.vreg_write_elem(vd, i, sew, value & mask);
                    }
                }
            } else {
                for i in start..vl {
                    if vm == 0 && !self.vmask_bit(i) {
                        continue;
                    }
                    let src = i + offset;
                    let value = if src < vlmax {
                        self.vreg_read_elem(vs2, src, sew)
                    } else {
                        0
                    };
                    self.vreg_write_elem(vd, i, sew, value & mask);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // viota.m: exclusive prefix sum of the vs2 mask bits.
        if funct6 == 0x14 && funct3 == 2 && rs1 == 16 {
            let mut sum = 0u64;
            for i in 0..vl {
                let bit = self.vreg_mask_bit(vs2, i);
                if i >= start && (vm != 0 || self.vmask_bit(i)) {
                    self.vreg_write_elem(vd, i, sew, sum & mask);
                }
                if bit {
                    sum = sum.wrapping_add(1);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vid.v vd: vd[i] = i (the element index).
        if funct3 == 2 && funct6 == 0x14 && rs1 == 17 {
            for i in start..vl {
                if vm != 0 || self.vmask_bit(i) {
                    self.vreg_write_elem(vd, i, sew, i & mask);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // OPMVV/OPMVX integer reductions (vredsum/vredand/.../vredmax):
        // vd[0] = vs1[0] op vs2[0..vl]; only element 0 of vd is written.
        if funct3 == 2 && funct6 <= 0x07 {
            let mut acc = self.vreg_read_elem(rs1, 0, sew);
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let v = self.vreg_read_elem(vs2, i, sew);
                acc = match funct6 {
                    0x00 => acc.wrapping_add(v),
                    0x01 => acc & v,
                    0x02 => acc | v,
                    0x03 => acc ^ v,
                    0x04 => {
                        if (acc & mask) <= (v & mask) {
                            acc
                        } else {
                            v
                        }
                    }
                    0x05 => {
                        if sext(acc) <= sext(v) {
                            acc
                        } else {
                            v
                        }
                    }
                    0x06 => {
                        if (acc & mask) >= (v & mask) {
                            acc
                        } else {
                            v
                        }
                    }
                    _ => {
                        if sext(acc) >= sext(v) {
                            acc
                        } else {
                            v
                        }
                    }
                } & mask;
            }
            self.vreg_write_elem(vd, 0, sew, acc & mask);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // OPMVV/OPMVX integer multiply (vmul.vv/vx).
        if (funct3 == 2 || funct3 == 6) && funct6 == 0x25 {
            for i in start..vl {
                let active = vm != 0 || self.vmask_bit(i);
                let a = self.vreg_read_elem(vs2, i, sew);
                let b = if funct3 == 6 {
                    self.regs[rs1 as usize]
                } else {
                    self.vreg_read_elem(rs1, i, sew)
                };
                if active {
                    self.vreg_write_elem(vd, i, sew, a.wrapping_mul(b) & mask);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // High multiply (vmulhu/vmulhsu/vmulh): the upper SEW bits of the
        // 2*SEW-bit product. The operands are extended into a 128-bit
        // two's complement value, multiplied modulo 2^128 and shifted
        // logically, which reproduces the reference model's int128 product.
        if matches!(funct6, 0x24 | 0x26 | 0x27) && matches!(funct3, 2 | 6) {
            let (a_signed, b_signed) = match funct6 {
                0x24 => (false, false), // vmulhu
                0x26 => (true, false),  // vmulhsu
                _ => (true, true),      // vmulh
            };
            let to_bits = |value: u64, signed: bool| -> u128 {
                if signed {
                    sext(value) as i128 as u128
                } else {
                    u128::from(value & mask)
                }
            };
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let a = to_bits(self.vreg_read_elem(vs2, i, sew), a_signed);
                let b = if funct3 == 6 {
                    to_bits(self.regs[rs1 as usize], b_signed)
                } else {
                    to_bits(self.vreg_read_elem(rs1, i, sew), b_signed)
                };
                let result = (a.wrapping_mul(b) >> bits) as u64;
                self.vreg_write_elem(vd, i, sew, result & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Integer division and remainder (vv/vx), following the scalar
        // RISC-V corner cases: division by zero yields all ones, remainder
        // by zero returns the dividend, and INT_MIN / -1 overflows to
        // INT_MIN (remainder 0).
        if (0x20..=0x23).contains(&funct6) && (funct3 == 2 || funct3 == 6) {
            let signed_min: i64 = if bits == 64 {
                i64::MIN
            } else {
                -(1i64 << (bits - 1))
            };
            for i in start..vl {
                let active = vm != 0 || self.vmask_bit(i);
                if !active {
                    continue;
                }
                let a = self.vreg_read_elem(vs2, i, sew);
                let b = if funct3 == 6 {
                    self.regs[rs1 as usize]
                } else {
                    self.vreg_read_elem(rs1, i, sew)
                };
                let result = match funct6 {
                    0x20 => (a & mask).checked_div(b & mask).unwrap_or(mask),
                    0x21 => {
                        let a = sext(a);
                        let b = sext(b);
                        if a == signed_min && b == -1 {
                            signed_min as u64
                        } else {
                            a.checked_div(b).map(|value| value as u64).unwrap_or(mask)
                        }
                    }
                    0x22 => (a & mask).checked_rem(b & mask).unwrap_or(a & mask),
                    _ => {
                        let a = sext(a);
                        let b = sext(b);
                        if a == signed_min && b == -1 {
                            0
                        } else {
                            a.checked_rem(b)
                                .map(|value| value as u64)
                                .unwrap_or(a as u64)
                        }
                    }
                };
                self.vreg_write_elem(vd, i, sew, result & mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Widening integer add/sub/multiply and multiply-accumulate. The
        // destination element is 2*SEW; results wider than 64 bits (SEW=64)
        // are reserved because ELEN=64 (EEW=2*SEW must not exceed ELEN).
        if (0x30..=0x38).contains(&funct6) || (0x3A..=0x3F).contains(&funct6) {
            let wide = sew * 2;
            let wide_bits = bits * 2;
            if wide_bits > 64 {
                self.illegal_insn();
                return false;
            }
            // Widening uses EMUL = 2*LMUL; RVV requires EMUL <= 8.
            if lmul_num * 2 > lmul_den * 8 {
                self.illegal_insn();
                return false;
            }
            let wide_mask = if wide_bits >= 64 {
                u64::MAX
            } else {
                (1u64 << wide_bits) - 1
            };
            let ext = |value: u64, source_bits: u64, signed: bool| -> u64 {
                let m = (1u64 << source_bits) - 1;
                let v = value & m;
                if signed && v & (1u64 << (source_bits - 1)) != 0 {
                    (v | !m) & wide_mask
                } else {
                    v
                }
            };
            let (a_signed, b_signed) = match funct6 {
                0x30 | 0x32 | 0x34 | 0x36 | 0x38 | 0x3C => (false, false),
                // vwmulsu: signed vs2 x unsigned vs1.
                0x3A => (true, false),
                // vwmaccus: signed vs2 x unsigned vs1 (only .vx exists).
                0x3E => (true, false),
                // vwmaccsu: unsigned vs2 x signed vs1.
                0x3F => (false, true),
                _ => (true, true),
            };
            let wide_b = (0x34..=0x37).contains(&funct6);
            let sub = matches!(funct6, 0x32 | 0x33 | 0x36 | 0x37);
            let mul = funct6 >= 0x38;
            let acc = funct6 >= 0x3C;
            for i in start..vl {
                let active = vm != 0 || self.vmask_bit(i);
                if !active {
                    continue;
                }
                // For .wv/.wx the first source (vs2) is the wide operand and
                // vs1/rs1 is the narrow one; other forms read both at SEW.
                let a = if wide_b {
                    self.vreg_read_elem(vs2, i, wide) & wide_mask
                } else {
                    ext(self.vreg_read_elem(vs2, i, sew), bits, a_signed)
                };
                let b = if funct3 == 6 {
                    ext(self.regs[rs1 as usize], bits, b_signed)
                } else {
                    ext(self.vreg_read_elem(rs1, i, sew), bits, b_signed)
                };
                let mut result = if mul {
                    a.wrapping_mul(b)
                } else if sub {
                    a.wrapping_sub(b)
                } else {
                    a.wrapping_add(b)
                };
                if acc {
                    result = result.wrapping_add(self.vreg_read_elem(vd, i, wide));
                }
                self.vreg_write_elem(vd, i, wide, result & wide_mask);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Integer comparisons: OPIVV/OPIVX/OPIVI only (funct3 2/6 are mask
        // logic / integer multiply forms, handled above or below).
        let is_compare = (0x18..=0x1F).contains(&funct6) && !matches!(funct3, 2 | 6);
        for i in start..vl {
            let active = vm != 0 || self.vmask_bit(i);
            let a = self.vreg_read_elem(vs2, i, sew);
            let b = if scalar_imm {
                imm5 as u64
            } else if scalar_op {
                xval
            } else {
                self.vreg_read_elem(rs1, i, sew)
            };
            // vmerge.vv*/vx*/vi* (vm=0) or vmv.v.* (vm=1).
            if funct6 == 0x17 {
                let val = if vm == 0 && !active { a } else { b };
                self.vreg_write_elem(vd, i, sew, val & mask);
                continue;
            }
            // Comparison results are mask bits, not element values.
            if is_compare {
                if !active {
                    continue;
                }
                let taken = match funct6 {
                    0x18 => (a & mask) == (b & mask),
                    0x19 => (a & mask) != (b & mask),
                    0x1A => (a & mask) < (b & mask),
                    0x1B => sext(a) < sext(b),
                    0x1C => (a & mask) <= (b & mask),
                    0x1D => sext(a) <= sext(b),
                    0x1E => (a & mask) > (b & mask),
                    _ => sext(a) > sext(b),
                };
                if taken {
                    self.vmask_set(vd, i);
                } else {
                    self.vmask_clear(vd, i);
                }
                continue;
            }
            if !active {
                continue;
            }
            // Shift-immediate forms use a zero-extended 5-bit amount
            // (zimm5), unlike the sign-extended simm5 of other VI ops.
            let shift_b = if scalar_imm {
                u64::from((raw >> 15) & 0x1F)
            } else {
                b
            };
            let result = match funct6 {
                0x00 => a.wrapping_add(b),
                0x02 => a.wrapping_sub(b),
                0x03 => b.wrapping_sub(a),
                0x04 => {
                    if (a & mask) <= (b & mask) {
                        a
                    } else {
                        b
                    }
                }
                0x05 => {
                    if sext(a) <= sext(b) {
                        a
                    } else {
                        b
                    }
                }
                0x06 => {
                    if (a & mask) >= (b & mask) {
                        a
                    } else {
                        b
                    }
                }
                0x07 => {
                    if sext(a) >= sext(b) {
                        a
                    } else {
                        b
                    }
                }
                0x09 => a & b,
                0x0A => a | b,
                0x0B => a ^ b,
                0x25 => a.wrapping_shl((shift_b & shamt_mask) as u32),
                0x28 => (a & mask).wrapping_shr((shift_b & shamt_mask) as u32),
                0x29 => sext(a).wrapping_shr((shift_b & shamt_mask) as u32) as u64,
                _ => {
                    self.illegal_insn();
                    return false;
                }
            };
            self.vreg_write_elem(vd, i, sew, result & mask);
        }
        self.csr.vstart = 0;
        self.mark_vector_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
        true
    }
}
