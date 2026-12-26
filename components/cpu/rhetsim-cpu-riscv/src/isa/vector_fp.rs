//! Vector floating-point instruction execution.

use super::*;

/// Decoded vector floating-point operands and vector configuration.
#[derive(Clone, Copy)]
pub(crate) struct VectorFpOp {
    pub(crate) raw: u32,
    pub(crate) funct3: u8,
    pub(crate) vd: u8,
    pub(crate) vs2: u8,
    pub(crate) rs1: u8,
    pub(crate) sew: u64,
    pub(crate) lmul_num: u64,
    pub(crate) lmul_den: u64,
}

impl ArchState {
    /// True when the vector floating-point encoding is implemented.
    ///
    /// Checked before any lane work, so a reserved selector or a missing
    /// operand form traps even with `vl == 0` or a fully cleared mask.
    pub(crate) fn fp_alu_encoding_supported(
        funct3: u8,
        funct6: u32,
        vm: u32,
        rs1: u8,
        vs2: u8,
    ) -> bool {
        match funct6 {
            // vfadd/vfsub/vfmin/vfmax/vfsgnj{,n,x}/vfdiv/vfmul (vv/vf).
            0x00 | 0x02 | 0x04 | 0x06 | 0x08 | 0x09 | 0x0A | 0x20 | 0x24 => {
                matches!(funct3, 1 | 5)
            }
            // vfrdiv/vfrsub and the FP slide-one forms are .vf only.
            0x21 | 0x27 | 0x0E | 0x0F => funct3 == 5,
            // vfredusum/vfredosum/vfredmin/vfredmax (vv only).
            0x01 | 0x03 | 0x05 | 0x07 => funct3 == 1,
            // vfmv.f.s (vs1=0) and vfmv.s.f (vs2=0) are unmasked moves.
            0x10 => {
                vm == 1
                    && match funct3 {
                        1 => rs1 == 0,
                        5 => vs2 == 0,
                        _ => false,
                    }
            }
            // vfmerge.vfm (vm=0) and vfmv.v.f (vm=1, vs2=0).
            0x17 => funct3 == 5 && (vm == 0 || vs2 == 0),
            // vfsqrt/vfrec7/vfrsqrt7/vfclass (vs1 is the unary selector).
            0x13 => funct3 == 1 && vm == 1 && matches!(rs1, 0 | 4 | 5 | 16),
            // vfcvt/vfwcvt/vfncvt (vs1 is the conversion selector; the
            // SEW-dependent legality table is checked in vector_fp_convert).
            0x12 => funct3 == 1,
            // FP compares; vmfgt/vmfge have no .vv form.
            0x18 | 0x19 | 0x1B | 0x1C => matches!(funct3, 1 | 5),
            0x1D | 0x1F => funct3 == 5,
            // vfmadd/vfnmadd/vfmsub/vfnmsub/vfmacc/vfnmacc/vfmsac/vfnmsac.
            0x28..=0x2F => matches!(funct3, 1 | 5),
            // Widening FP add/sub/mul/macc and the wide reductions. The
            // integer widening forms share these funct6 values with
            // funct3 2/6 and are dispatched before this gate.
            0x30 | 0x32 | 0x34 | 0x36 | 0x38 | 0x3C..=0x3F => matches!(funct3, 1 | 5),
            0x31 | 0x33 => funct3 == 1,
            _ => false,
        }
    }
    /// `vfclass` result bits (bit 0 = -inf ... bit 9 = qNaN).
    pub(crate) fn fp_classify(bits: u64, width: u64) -> u64 {
        let exp_bits = if width == 32 { 8 } else { 11 };
        let mant_bits = width - 1 - exp_bits;
        let sign = bits >> (width - 1) & 1 != 0;
        let exp = (bits >> mant_bits) & ((1u64 << exp_bits) - 1);
        let mant = bits & ((1u64 << mant_bits) - 1);
        if exp == 0 {
            if mant == 0 {
                if sign {
                    1 << 3 // -0
                } else {
                    1 << 4 // +0
                }
            } else if sign {
                1 << 2 // negative subnormal
            } else {
                1 << 5 // positive subnormal
            }
        } else if exp == (1u64 << exp_bits) - 1 {
            if mant == 0 {
                if sign {
                    1 << 0 // -inf
                } else {
                    1 << 7 // +inf
                }
            } else if mant & (1u64 << (mant_bits - 1)) == 0 {
                1 << 8 // signaling NaN
            } else {
                1 << 9 // quiet NaN
            }
        } else if sign {
            1 << 1 // negative normal
        } else {
            1 << 6 // positive normal
        }
    }
    /// RISC-V FMIN/FMAX semantics: one NaN operand returns the other
    /// operand, two NaNs return canonical NaN, and the signed zero of the
    /// chosen sign wins. Invalid is raised only for signaling NaNs.
    pub(crate) fn fp_minmax_f32(a_bits: u32, b_bits: u32, max: bool) -> (u32, u32) {
        let mut flags = 0;
        if fp_math::is_snan_f32(a_bits) || fp_math::is_snan_f32(b_bits) {
            flags |= fp_math::FFLAG_NV;
        }
        let result = if fp_math::is_nan_f32(a_bits) && fp_math::is_nan_f32(b_bits) {
            fp_math::CANONICAL_F32
        } else if fp_math::is_nan_f32(a_bits) {
            b_bits
        } else if fp_math::is_nan_f32(b_bits) {
            a_bits
        } else {
            let a = f32::from_bits(a_bits);
            let b = f32::from_bits(b_bits);
            if a == 0.0 && b == 0.0 {
                let negative = a_bits & 0x8000_0000 != 0;
                let other_negative = b_bits & 0x8000_0000 != 0;
                if max {
                    if negative && other_negative {
                        0x8000_0000
                    } else {
                        0
                    }
                } else if negative || other_negative {
                    0x8000_0000
                } else {
                    0
                }
            } else if (max && a < b) || (!max && a > b) {
                b_bits
            } else {
                a_bits
            }
        };
        (result, flags)
    }
    pub(crate) fn fp_minmax_f64(a_bits: u64, b_bits: u64, max: bool) -> (u64, u32) {
        let mut flags = 0;
        if fp_math::is_snan_f64(a_bits) || fp_math::is_snan_f64(b_bits) {
            flags |= fp_math::FFLAG_NV;
        }
        let result = if fp_math::is_nan_f64(a_bits) && fp_math::is_nan_f64(b_bits) {
            fp_math::CANONICAL_F64
        } else if fp_math::is_nan_f64(a_bits) {
            b_bits
        } else if fp_math::is_nan_f64(b_bits) {
            a_bits
        } else {
            let a = f64::from_bits(a_bits);
            let b = f64::from_bits(b_bits);
            if a == 0.0 && b == 0.0 {
                let negative = a_bits & 0x8000_0000_0000_0000 != 0;
                let other_negative = b_bits & 0x8000_0000_0000_0000 != 0;
                if max {
                    if negative && other_negative {
                        0x8000_0000_0000_0000
                    } else {
                        0
                    }
                } else if negative || other_negative {
                    0x8000_0000_0000_0000
                } else {
                    0
                }
            } else if (max && a < b) || (!max && a > b) {
                b_bits
            } else {
                a_bits
            }
        };
        (result, flags)
    }
    /// Vector floating-point ALU (OPFVV/OPFVF, funct3 1/5).
    ///
    /// Only SEW=32/64 is modelled; FP16/bf16 are outside the K230 profile
    /// and stay reserved. Arithmetic runs under the dynamic `frm` with one
    /// host rounding-mode/fenv bracket per instruction, and inactive lanes
    /// are not executed, so they cannot raise flags.
    pub(crate) fn vector_fp(&mut self, op: VectorFpOp) -> bool {
        let VectorFpOp {
            raw,
            funct3,
            vd,
            vs2,
            rs1,
            sew,
            lmul_num,
            lmul_den,
        } = op;
        let funct6 = (raw >> 26) & 0x3F;
        let vm = (raw >> 25) & 1;
        if !Self::fp_alu_encoding_supported(funct3, funct6, vm, rs1, vs2) {
            self.illegal_insn();
            return false;
        }
        if !self.require_fp() {
            return false;
        }
        if !matches!(sew, 4 | 8) {
            self.illegal_insn();
            return false;
        }
        if funct6 == 0x12 {
            return self.vector_fp_convert(op);
        }
        if (0x30..=0x3F).contains(&funct6) {
            return self.vector_fp_widen(op);
        }
        let double = sew == 8;
        let vl = self.csr.vl;
        let start = self.csr.vstart.min(vl);
        let frm = self.frm();
        let scalar = self.fregs[rs1 as usize];

        // vfmv.f.s / vfmv.s.f: moves between an integer and an FP register;
        // the scalar-width conversion is NaN-boxing, never rounding.
        if funct6 == 0x10 {
            if funct3 == 1 {
                let bits = self.vreg_read_elem(vs2, 0, sew);
                let value = if double {
                    bits
                } else {
                    fp_math::nan_box(bits as u32)
                };
                self.set_rd(vd, value);
            } else if start < vl {
                let bits = if double {
                    scalar
                } else {
                    u64::from(fp_math::single_bits(scalar))
                };
                self.vreg_write_elem(vd, 0, sew, bits);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfmerge.vfm picks the scalar into masked lanes and vs2 elsewhere;
        // vfmv.v.f broadcasts the scalar to every element.
        if funct6 == 0x17 {
            let scalar_bits = if double {
                scalar
            } else {
                u64::from(fp_math::single_bits(scalar))
            };
            for i in start..vl {
                let value = if vm == 0 && !self.vmask_bit(i) {
                    self.vreg_read_elem(vs2, i, sew)
                } else {
                    scalar_bits
                };
                self.vreg_write_elem(vd, i, sew, value);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfslide1up.vf / vfslide1down.vf: a one-element shift with the
        // scalar entering at the boundary. slide1up requires distinct
        // vd/vs2 groups; masked-off lanes stay undisturbed.
        if funct6 == 0x0E || funct6 == 0x0F {
            let lmul_emul = Emul::new(sew, sew, lmul_num, lmul_den);
            if (vm == 0 && vd == 0)
                || !lmul_emul.aligned(vd)
                || !lmul_emul.aligned(vs2)
                || (funct6 == 0x0E && vd == vs2)
            {
                self.illegal_insn();
                return false;
            }
            let scalar_bits = if double {
                scalar
            } else {
                u64::from(fp_math::single_bits(scalar))
            };
            if funct6 == 0x0E {
                for i in (start..vl).rev() {
                    if vm == 0 && !self.vmask_bit(i) {
                        continue;
                    }
                    let value = if i == 0 {
                        scalar_bits
                    } else {
                        self.vreg_read_elem(vs2, i - 1, sew)
                    };
                    self.vreg_write_elem(vd, i, sew, value);
                }
            } else {
                for i in start..vl {
                    if vm == 0 && !self.vmask_bit(i) {
                        continue;
                    }
                    let value = if i + 1 == vl {
                        scalar_bits
                    } else {
                        self.vreg_read_elem(vs2, i + 1, sew)
                    };
                    self.vreg_write_elem(vd, i, sew, value);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfrec7.v / vfrsqrt7.v: 7-bit reciprocal estimates. These use the
        // dynamic rounding mode only to pick the boundary result for
        // subnormal inputs.
        if funct6 == 0x13 && (rs1 == 4 || rs1 == 5) {
            let mut flags = 0;
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let bits = self.vreg_read_elem(vs2, i, sew);
                let (result, raised) = if rs1 == 4 {
                    if double {
                        fp_math::recip7_f64(bits, frm)
                    } else {
                        let (result, raised) = fp_math::recip7_f32(bits as u32, frm);
                        (u64::from(result), raised)
                    }
                } else if double {
                    fp_math::rsqrt7_f64(bits, frm)
                } else {
                    let (result, raised) = fp_math::rsqrt7_f32(bits as u32, frm);
                    (u64::from(result), raised)
                };
                flags |= raised;
                self.vreg_write_elem(vd, i, sew, result);
            }
            self.add_fflags(flags);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfclass.v: classify each element into an integer bit mask.
        if funct6 == 0x13 && rs1 == 16 {
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let bits = self.vreg_read_elem(vs2, i, sew);
                let class = Self::fp_classify(bits, sew * 8);
                self.vreg_write_elem(vd, i, sew, class);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfsqrt.v (selector 0; vfrec7/vfrsqrt7 stay reserved for now).
        if funct6 == 0x13 && rs1 == 0 {
            fp_math::begin(7, frm);
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                if double {
                    let value = fp_math::barrier(f64::from_bits(self.vreg_read_elem(vs2, i, sew)));
                    let result = fp_math::canonical_f64(fp_math::barrier(value.sqrt()));
                    self.vreg_write_elem(vd, i, sew, result.to_bits());
                } else {
                    let value =
                        fp_math::barrier(f32::from_bits(self.vreg_read_elem(vs2, i, sew) as u32));
                    let result = fp_math::canonical_f32(fp_math::barrier(value.sqrt()));
                    self.vreg_write_elem(vd, i, sew, u64::from(result.to_bits()));
                }
            }
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // FP compares write mask bits; inactive lanes leave the destination
        // bit untouched. vmfeq/vmfne raise invalid only for sNaNs, the
        // ordering compares for any NaN.
        if matches!(funct6, 0x18 | 0x19 | 0x1B | 0x1C | 0x1D | 0x1F) {
            let mut flags = 0;
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let (taken, any_nan, signaling) = if double {
                    let a_bits = self.vreg_read_elem(vs2, i, sew);
                    let b_bits = if funct3 == 5 {
                        scalar
                    } else {
                        self.vreg_read_elem(rs1, i, sew)
                    };
                    let a = f64::from_bits(a_bits);
                    let b = f64::from_bits(b_bits);
                    (
                        match funct6 {
                            0x18 => a == b,
                            0x19 => a <= b,
                            0x1B => a < b,
                            0x1C => a != b,
                            0x1D => a > b,
                            _ => a >= b,
                        },
                        fp_math::is_nan_f64(a_bits) || fp_math::is_nan_f64(b_bits),
                        fp_math::is_snan_f64(a_bits) || fp_math::is_snan_f64(b_bits),
                    )
                } else {
                    let a_bits = self.vreg_read_elem(vs2, i, sew) as u32;
                    let b_bits = if funct3 == 5 {
                        fp_math::single_bits(scalar)
                    } else {
                        self.vreg_read_elem(rs1, i, sew) as u32
                    };
                    let a = f32::from_bits(a_bits);
                    let b = f32::from_bits(b_bits);
                    (
                        match funct6 {
                            0x18 => a == b,
                            0x19 => a <= b,
                            0x1B => a < b,
                            0x1C => a != b,
                            0x1D => a > b,
                            _ => a >= b,
                        },
                        fp_math::is_nan_f32(a_bits) || fp_math::is_nan_f32(b_bits),
                        fp_math::is_snan_f32(a_bits) || fp_math::is_snan_f32(b_bits),
                    )
                };
                if matches!(funct6, 0x18 | 0x1C) {
                    if signaling {
                        flags |= fp_math::FFLAG_NV;
                    }
                } else if any_nan {
                    flags |= fp_math::FFLAG_NV;
                }
                if taken {
                    self.vmask_set(vd, i);
                } else {
                    self.vmask_clear(vd, i);
                }
            }
            self.add_fflags(flags);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Elementwise arithmetic: vfadd/vfsub/vfrsub/vfmul/vfdiv/vfrdiv.
        if matches!(funct6, 0x00 | 0x02 | 0x20 | 0x21 | 0x24 | 0x27) {
            fp_math::begin(7, frm);
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                if double {
                    let a = fp_math::barrier(f64::from_bits(self.vreg_read_elem(vs2, i, sew)));
                    let b = fp_math::barrier(if funct3 == 5 {
                        f64::from_bits(scalar)
                    } else {
                        f64::from_bits(self.vreg_read_elem(rs1, i, sew))
                    });
                    let result = fp_math::barrier(match funct6 {
                        0x00 => a + b,
                        0x02 => a - b,
                        0x20 => a / b,
                        0x21 => b / a,
                        0x24 => a * b,
                        _ => b - a,
                    });
                    let result = fp_math::canonical_f64(result);
                    self.vreg_write_elem(vd, i, sew, result.to_bits());
                } else {
                    let a =
                        fp_math::barrier(f32::from_bits(self.vreg_read_elem(vs2, i, sew) as u32));
                    let b = fp_math::barrier(if funct3 == 5 {
                        fp_math::single_value(scalar)
                    } else {
                        f32::from_bits(self.vreg_read_elem(rs1, i, sew) as u32)
                    });
                    let result = fp_math::barrier(match funct6 {
                        0x00 => a + b,
                        0x02 => a - b,
                        0x20 => a / b,
                        0x21 => b / a,
                        0x24 => a * b,
                        _ => b - a,
                    });
                    let result = fp_math::canonical_f32(result);
                    self.vreg_write_elem(vd, i, sew, u64::from(result.to_bits()));
                }
            }
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfmin/vfmax with RISC-V NaN and signed-zero rules.
        if funct6 == 0x04 || funct6 == 0x06 {
            let max = funct6 == 0x06;
            let mut flags = 0;
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                if double {
                    let a = self.vreg_read_elem(vs2, i, sew);
                    let b = if funct3 == 5 {
                        scalar
                    } else {
                        self.vreg_read_elem(rs1, i, sew)
                    };
                    let (result, raised) = Self::fp_minmax_f64(a, b, max);
                    flags |= raised;
                    self.vreg_write_elem(vd, i, sew, result);
                } else {
                    let a = self.vreg_read_elem(vs2, i, sew) as u32;
                    let b = if funct3 == 5 {
                        fp_math::single_bits(scalar)
                    } else {
                        self.vreg_read_elem(rs1, i, sew) as u32
                    };
                    let (result, raised) = Self::fp_minmax_f32(a, b, max);
                    flags |= raised;
                    self.vreg_write_elem(vd, i, sew, u64::from(result));
                }
            }
            self.add_fflags(flags);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfsgnj/vfsgnjn/vfsgnjx: bitwise sign injection, no flags.
        if matches!(funct6, 0x08..=0x0A) {
            let sign_bit = if double { 1u64 << 63 } else { 1u64 << 31 };
            let data_mask = !sign_bit;
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let a = self.vreg_read_elem(vs2, i, sew);
                let b = if funct3 == 5 {
                    if double {
                        scalar
                    } else {
                        u64::from(fp_math::single_bits(scalar))
                    }
                } else {
                    self.vreg_read_elem(rs1, i, sew)
                };
                let sign = match funct6 {
                    0x08 => b & sign_bit,
                    0x09 => !b & sign_bit,
                    _ => (a ^ b) & sign_bit,
                };
                self.vreg_write_elem(vd, i, sew, (a & data_mask) | sign);
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // Fused multiply-add family. The product operands are vs2/vs1 for
        // the accumulate forms and vd/vs1 for the add forms; the addend is
        // the other source (or vd), matching the RVV 1.0 operand order.
        if (0x28..=0x2F).contains(&funct6) {
            fp_math::begin(7, frm);
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                if double {
                    let addend = fp_math::barrier(if funct6 <= 0x2B {
                        f64::from_bits(self.vreg_read_elem(vs2, i, sew))
                    } else {
                        f64::from_bits(self.vreg_read_elem(vd, i, sew))
                    });
                    let product = fp_math::barrier(if funct6 <= 0x2B {
                        f64::from_bits(self.vreg_read_elem(vd, i, sew))
                    } else {
                        f64::from_bits(self.vreg_read_elem(vs2, i, sew))
                    });
                    let factor = fp_math::barrier(if funct3 == 5 {
                        f64::from_bits(scalar)
                    } else {
                        f64::from_bits(self.vreg_read_elem(rs1, i, sew))
                    });
                    let negate = matches!(funct6, 0x29 | 0x2B | 0x2D | 0x2F);
                    let subtract = matches!(funct6, 0x29 | 0x2A | 0x2D | 0x2E);
                    let result = fp_math::barrier(if negate {
                        if subtract {
                            fp_math::fma_f64(-product, factor, -addend)
                        } else {
                            fp_math::fma_f64(-product, factor, addend)
                        }
                    } else if subtract {
                        fp_math::fma_f64(product, factor, -addend)
                    } else {
                        fp_math::fma_f64(product, factor, addend)
                    });
                    let result = fp_math::canonical_f64(result);
                    self.vreg_write_elem(vd, i, sew, result.to_bits());
                } else {
                    let addend = fp_math::barrier(if funct6 <= 0x2B {
                        f32::from_bits(self.vreg_read_elem(vs2, i, sew) as u32)
                    } else {
                        f32::from_bits(self.vreg_read_elem(vd, i, sew) as u32)
                    });
                    let product = fp_math::barrier(if funct6 <= 0x2B {
                        f32::from_bits(self.vreg_read_elem(vd, i, sew) as u32)
                    } else {
                        f32::from_bits(self.vreg_read_elem(vs2, i, sew) as u32)
                    });
                    let factor = fp_math::barrier(if funct3 == 5 {
                        fp_math::single_value(scalar)
                    } else {
                        f32::from_bits(self.vreg_read_elem(rs1, i, sew) as u32)
                    });
                    let negate = matches!(funct6, 0x29 | 0x2B | 0x2D | 0x2F);
                    let subtract = matches!(funct6, 0x29 | 0x2A | 0x2D | 0x2E);
                    let result = fp_math::barrier(if negate {
                        if subtract {
                            fp_math::fma_f32(-product, factor, -addend)
                        } else {
                            fp_math::fma_f32(-product, factor, addend)
                        }
                    } else if subtract {
                        fp_math::fma_f32(product, factor, -addend)
                    } else {
                        fp_math::fma_f32(product, factor, addend)
                    });
                    let result = fp_math::canonical_f32(result);
                    self.vreg_write_elem(vd, i, sew, u64::from(result.to_bits()));
                }
            }
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // vfredusum/vfredosum/vfredmin/vfredmax. vd[0] is written only when
        // vl > 0; with no active lane a sum canonicalizes a NaN accumulator,
        // while min/max copy it through unchanged.
        if matches!(funct6, 0x01 | 0x03 | 0x05 | 0x07) {
            if vl > 0 {
                let acc_bits = self.vreg_read_elem(rs1, 0, sew);
                let mut active = false;
                if funct6 == 0x01 || funct6 == 0x03 {
                    fp_math::begin(7, frm);
                    if double {
                        let mut acc = fp_math::barrier(f64::from_bits(acc_bits));
                        for i in 0..vl {
                            if vm == 0 && !self.vmask_bit(i) {
                                continue;
                            }
                            active = true;
                            let lane =
                                fp_math::barrier(f64::from_bits(self.vreg_read_elem(vs2, i, sew)));
                            acc = fp_math::canonical_f64(fp_math::barrier(acc + lane));
                        }
                        if active {
                            self.vreg_write_elem(vd, 0, sew, acc.to_bits());
                        }
                    } else {
                        let mut acc = fp_math::barrier(f32::from_bits(acc_bits as u32));
                        for i in 0..vl {
                            if vm == 0 && !self.vmask_bit(i) {
                                continue;
                            }
                            active = true;
                            let lane = fp_math::barrier(f32::from_bits(
                                self.vreg_read_elem(vs2, i, sew) as u32,
                            ));
                            acc = fp_math::canonical_f32(fp_math::barrier(acc + lane));
                        }
                        if active {
                            self.vreg_write_elem(vd, 0, sew, u64::from(acc.to_bits()));
                        }
                    }
                    let flags = fp_math::end();
                    self.add_fflags(flags);
                    if !active {
                        // Canonicalize a NaN accumulator and flag an sNaN.
                        let (nan, snan) = if double {
                            (
                                fp_math::is_nan_f64(acc_bits),
                                fp_math::is_snan_f64(acc_bits),
                            )
                        } else {
                            (
                                fp_math::is_nan_f32(acc_bits as u32),
                                fp_math::is_snan_f32(acc_bits as u32),
                            )
                        };
                        if nan {
                            if snan {
                                self.add_fflags(fp_math::FFLAG_NV);
                            }
                            let canonical = if double {
                                fp_math::CANONICAL_F64
                            } else {
                                u64::from(fp_math::CANONICAL_F32)
                            };
                            self.vreg_write_elem(vd, 0, sew, canonical);
                        } else {
                            self.vreg_write_elem(vd, 0, sew, acc_bits);
                        }
                    }
                } else {
                    let max = funct6 == 0x07;
                    let mut flags = 0;
                    let mut acc = acc_bits;
                    for i in 0..vl {
                        if vm == 0 && !self.vmask_bit(i) {
                            continue;
                        }
                        active = true;
                        let lane = self.vreg_read_elem(vs2, i, sew);
                        let (result, raised) = if double {
                            Self::fp_minmax_f64(acc, lane, max)
                        } else {
                            let (r, f) = Self::fp_minmax_f32(acc as u32, lane as u32, max);
                            (u64::from(r), f)
                        };
                        flags |= raised;
                        acc = result;
                    }
                    self.add_fflags(flags);
                    if active {
                        self.vreg_write_elem(vd, 0, sew, acc);
                    } else {
                        self.vreg_write_elem(vd, 0, sew, acc_bits);
                    }
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        self.illegal_insn();
        false
    }
    /// vfcvt/vfwcvt/vfncvt: OPFVV funct6 0x12 with the conversion selector
    /// in vs1. Integer results saturate with invalid on NaN/out-of-range and
    /// raise inexact only for in-range values; float results use canonical
    /// NaNs and the dynamic rounding mode unless the form says `.rtz`/`.rod`.
    pub(crate) fn vector_fp_convert(&mut self, op: VectorFpOp) -> bool {
        let VectorFpOp {
            raw,
            vd,
            vs2,
            rs1: selector,
            sew,
            lmul_num,
            lmul_den,
            ..
        } = op;
        let vm = (raw >> 25) & 1;
        // vfcvt converts within SEW. vfwcvt reads SEW and writes 2*SEW;
        // vfncvt reads 2*SEW and writes SEW. With ELEN=64 and no FP16
        // vector support only SEW=32 is legal for the last two groups.
        let (src_sew, dst_sew) = match selector {
            0 | 1 | 2 | 3 | 6 | 7 => (sew, sew),
            8 | 9 | 10 | 11 | 12 | 14 | 15 => (4, 8),
            16..=23 => (8, 4),
            _ => {
                self.illegal_insn();
                return false;
            }
        };
        if src_sew != dst_sew && (sew != 4 || lmul_num * 2 > lmul_den * 8) {
            self.illegal_insn();
            return false;
        }
        let vl = self.csr.vl;
        let start = self.csr.vstart.min(vl);
        let frm = self.frm();
        let width = (src_sew * 8) as u32;
        let src_double = src_sew == 8;
        let dst_double = dst_sew == 8;
        let mut flags = 0;
        for i in start..vl {
            if vm == 0 && !self.vmask_bit(i) {
                continue;
            }
            let src = self.vreg_read_elem(vs2, i, src_sew);
            let src_float = if src_double {
                f64::from_bits(src)
            } else {
                f64::from(f32::from_bits(src as u32))
            };
            let (result, raised) = match selector {
                // vfcvt.xu.f / vfcvt.x.f.
                0 | 1 => fp_math::fcvt_to_int_width(src_float, width, selector == 1, 7, frm),
                // vfcvt.f.xu / vfcvt.f.x.
                2 | 3 => {
                    fp_math::fcvt_from_int_width(src, width, selector == 3, dst_double, 7, frm)
                }
                // vfcvt.rtz.xu.f / vfcvt.rtz.x.f.
                6 | 7 => fp_math::fcvt_to_int_width(src_float, width, selector == 7, 1, frm),
                // vfwcvt.xu.f / vfwcvt.x.f: f32 -> 64-bit integer.
                8 | 9 => fp_math::fcvt_to_int_width(src_float, 64, selector == 9, 7, frm),
                // vfwcvt.f.xu / vfwcvt.f.x: 32-bit integer -> f64.
                10 | 11 => fp_math::fcvt_from_int_width(src, 32, selector == 11, true, 7, frm),
                // vfwcvt.f.f: exact widening with canonical NaN.
                12 => fp_math::f32_to_f64_bits(src as u32),
                // vfwcvt.rtz.xu.f / vfwcvt.rtz.x.f.
                14 | 15 => fp_math::fcvt_to_int_width(src_float, 64, selector == 15, 1, frm),
                // vfncvt.xu.f / vfncvt.x.f: f64 -> 32-bit integer.
                16 | 17 => fp_math::fcvt_to_int_width(src_float, 32, selector == 17, 7, frm),
                // vfncvt.f.xu / vfncvt.f.x: 64-bit integer -> f32.
                18 | 19 => fp_math::fcvt_from_int_width(src, 64, selector == 19, false, 7, frm),
                // vfncvt.f.f with the dynamic rounding mode.
                20 => {
                    let (result, raised) =
                        fp_math::f64_to_f32_round(src, fp_math::effective_rm(7, frm));
                    (u64::from(result), raised)
                }
                // vfncvt.rod.f.f: round-to-odd.
                21 => {
                    let (result, raised) = fp_math::f64_to_f32_round(src, 5);
                    (u64::from(result), raised)
                }
                // vfncvt.rtz.xu.f / vfncvt.rtz.x.f.
                _ => fp_math::fcvt_to_int_width(src_float, 32, selector == 23, 1, frm),
            };
            flags |= raised;
            self.vreg_write_elem(vd, i, dst_sew, result);
        }
        self.add_fflags(flags);
        self.csr.vstart = 0;
        self.mark_vector_dirty();
        self.mark_fp_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
        true
    }
    /// Widening FP add/sub/mul/macc and the wide reductions. Sources are
    /// f32 (SEW=32), destinations and accumulators are f64. With ELEN=64 a
    /// wider source would need EEW=128, so SEW=64 stays reserved.
    pub(crate) fn vector_fp_widen(&mut self, op: VectorFpOp) -> bool {
        let VectorFpOp {
            raw,
            funct3,
            vd,
            vs2,
            rs1,
            sew,
            lmul_num,
            lmul_den,
        } = op;
        let funct6 = (raw >> 26) & 0x3F;
        let vm = (raw >> 25) & 1;
        if sew != 4 || lmul_num * 2 > lmul_den * 8 {
            self.illegal_insn();
            return false;
        }
        let wide = 8u64;
        let vl = self.csr.vl;
        let start = self.csr.vstart.min(vl);
        let frm = self.frm();
        let scalar = self.fregs[rs1 as usize];

        // vfwredusum.vs / vfwredosum.vs: acc is vs1[0] at 2*SEW, lanes are
        // f32 widened to f64.
        if funct6 == 0x31 || funct6 == 0x33 {
            if vl > 0 {
                let acc_bits = self.vreg_read_elem(rs1, 0, wide);
                let mut active = false;
                let mut flags = 0;
                fp_math::begin(7, frm);
                let mut acc = fp_math::barrier(f64::from_bits(acc_bits));
                for i in 0..vl {
                    if vm == 0 && !self.vmask_bit(i) {
                        continue;
                    }
                    active = true;
                    let (lane, raised) =
                        fp_math::f32_to_f64_bits(self.vreg_read_elem(vs2, i, sew) as u32);
                    flags |= raised;
                    acc = fp_math::canonical_f64(fp_math::barrier(
                        acc + fp_math::barrier(f64::from_bits(lane)),
                    ));
                }
                let host = fp_math::end();
                self.add_fflags(flags | host);
                if active {
                    self.vreg_write_elem(vd, 0, wide, acc.to_bits());
                } else if fp_math::is_nan_f64(acc_bits) {
                    if fp_math::is_snan_f64(acc_bits) {
                        self.add_fflags(fp_math::FFLAG_NV);
                    }
                    self.vreg_write_elem(vd, 0, wide, fp_math::CANONICAL_F64);
                } else {
                    self.vreg_write_elem(vd, 0, wide, acc_bits);
                }
            }
            self.csr.vstart = 0;
            self.mark_vector_dirty();
            self.mark_fp_dirty();
            self.pc = self.pc.wrapping_add(self.insn_size);
            return true;
        }

        // .wv/.wf read vs2 at 2*SEW; the other forms widen vs2 and vs1/rs1
        // from f32. The macc forms accumulate in vd with one f64 rounding.
        let wide_vs2 = funct6 == 0x34 || funct6 == 0x36;
        let mul = funct6 == 0x38;
        let fused = funct6 >= 0x3C;
        let negate = funct6 == 0x3D || funct6 == 0x3F;
        let subtract = funct6 == 0x3D || funct6 == 0x3E;
        let sub = funct6 == 0x32 || funct6 == 0x36;
        let mut flags = 0;
        fp_math::begin(7, frm);
        for i in start..vl {
            if vm == 0 && !self.vmask_bit(i) {
                continue;
            }
            let (a, raised_a) = if wide_vs2 {
                (f64::from_bits(self.vreg_read_elem(vs2, i, wide)), 0)
            } else {
                let (bits, raised) =
                    fp_math::f32_to_f64_bits(self.vreg_read_elem(vs2, i, sew) as u32);
                (f64::from_bits(bits), raised)
            };
            flags |= raised_a;
            let a = fp_math::barrier(a);
            let (b, raised_b) = if funct3 == 5 {
                fp_math::f32_to_f64_bits(fp_math::single_bits(scalar))
            } else {
                fp_math::f32_to_f64_bits(self.vreg_read_elem(rs1, i, sew) as u32)
            };
            flags |= raised_b;
            let b = fp_math::barrier(f64::from_bits(b));
            let result = fp_math::barrier(if fused {
                let addend = f64::from_bits(self.vreg_read_elem(vd, i, wide));
                if negate {
                    if subtract {
                        fp_math::fma_f64(-a, b, -addend)
                    } else {
                        fp_math::fma_f64(-a, b, addend)
                    }
                } else if subtract {
                    fp_math::fma_f64(a, b, -addend)
                } else {
                    fp_math::fma_f64(a, b, addend)
                }
            } else if mul {
                a * b
            } else if sub {
                a - b
            } else {
                a + b
            });
            let result = fp_math::canonical_f64(result);
            self.vreg_write_elem(vd, i, wide, result.to_bits());
        }
        let host = fp_math::end();
        self.add_fflags(flags | host);
        self.csr.vstart = 0;
        self.mark_vector_dirty();
        self.mark_fp_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
        true
    }
}
