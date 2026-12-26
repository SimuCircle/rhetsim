//! Floating-point helpers and scalar FP instruction execution.

use super::*;

/// Decoded fused multiply-add operands for [`ArchState::execute_fp_fma`].
#[derive(Clone, Copy)]
pub(crate) struct FpFmaOp {
    pub(crate) opcode: u8,
    pub(crate) funct7: u8,
    pub(crate) rm: u8,
    pub(crate) rd: u8,
    pub(crate) rs1: u8,
    pub(crate) rs2: u8,
    pub(crate) rs3: u8,
}

impl ArchState {
    /// FP instructions and the fflags/frm/fcsr CSRs are illegal when the
    /// CPU profile/current misa lacks F or while `mstatus.FS` is Off.
    pub(crate) fn require_fp(&mut self) -> bool {
        if !self.cpu_type.has_fp()
            || !self.csr.has_fp()
            || self.csr.mstatus & csr::MSTATUS_FS_MASK == 0
        {
            self.illegal_insn();
            false
        } else {
            true
        }
    }

    /// Double-precision instructions additionally require D in the profile,
    /// current misa and an enabled FP state.
    pub(crate) fn require_double(&mut self) -> bool {
        if !self.cpu_type.has_double()
            || !self.csr.has_double()
            || self.csr.mstatus & csr::MSTATUS_FS_MASK == 0
            || !self.cpu_type.has_fp()
            || !self.csr.has_fp()
        {
            self.illegal_insn();
            false
        } else {
            true
        }
    }

    /// Whether an OP-FP funct7 operates on binary64 values (format bit D, or
    /// FCVT.S.D which converts a double source to single).
    pub(crate) fn fp_op_needs_double(funct7: u8) -> bool {
        funct7 & 1 != 0 || funct7 == 0x20
    }
    pub fn fp32(&self, r: u8) -> f32 {
        f32::from_bits(self.fregs[r as usize] as u32)
    }
    pub fn fp64(&self, r: u8) -> f64 {
        f64::from_bits(self.fregs[r as usize])
    }
    pub fn set_fp32(&mut self, r: u8, value: f32) {
        self.fregs[r as usize] = 0xFFFF_FFFF_0000_0000 | value.to_bits() as u64;
    }
    pub(crate) fn set_fp32_bits(&mut self, r: u8, bits: u32) {
        self.fregs[r as usize] = 0xFFFF_FFFF_0000_0000 | bits as u64;
    }
    pub fn set_fp64(&mut self, r: u8, value: f64) {
        self.fregs[r as usize] = value.to_bits();
    }
    pub(crate) fn mark_fp_dirty(&mut self) {
        self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
    }
    pub(crate) fn frm(&self) -> u8 {
        ((self.csr.fcsr >> 5) & 0x7) as u8
    }
    pub(crate) fn add_fflags(&mut self, flags: u32) {
        if flags != 0 {
            self.csr.fcsr |= flags;
        }
    }
    pub(crate) fn fp_binary(&mut self, is_double: bool, rm: u8, rd: u8, rs1: u8, rs2: u8, op: u8) {
        let frm = self.frm();
        fp_math::begin(rm, frm);
        if is_double {
            let a = fp_math::barrier(f64::from_bits(self.fregs[rs1 as usize]));
            let b = fp_math::barrier(f64::from_bits(self.fregs[rs2 as usize]));
            let value = fp_math::barrier(match op {
                0 => a + b,
                1 => a - b,
                2 => a * b,
                _ => a / b,
            });
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.fregs[rd as usize] = fp_math::canonical_f64(value).to_bits();
        } else {
            let a = fp_math::barrier(fp_math::single_value(self.fregs[rs1 as usize]));
            let b = fp_math::barrier(fp_math::single_value(self.fregs[rs2 as usize]));
            let value = fp_math::barrier(match op {
                0 => a + b,
                1 => a - b,
                2 => a * b,
                _ => a / b,
            });
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.fregs[rd as usize] = fp_math::nan_box(fp_math::canonical_f32(value).to_bits());
        }
    }
    pub(crate) fn fp_sqrt(&mut self, is_double: bool, rm: u8, rd: u8, rs1: u8) {
        let frm = self.frm();
        fp_math::begin(rm, frm);
        if is_double {
            let a = fp_math::barrier(f64::from_bits(self.fregs[rs1 as usize]));
            let value = fp_math::barrier(a.sqrt());
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.fregs[rd as usize] = fp_math::canonical_f64(value).to_bits();
        } else {
            let a = fp_math::barrier(fp_math::single_value(self.fregs[rs1 as usize]));
            let value = fp_math::barrier(a.sqrt());
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.fregs[rd as usize] = fp_math::nan_box(fp_math::canonical_f32(value).to_bits());
        }
    }
    /// RISC-V FMIN/FMAX semantics: a single NaN operand is ignored, two NaN
    /// operands produce the canonical NaN, and two zeros keep the sign the
    /// instruction requires.
    pub(crate) fn fp_minmax(a: f64, b: f64, take_max: bool) -> f64 {
        if a.is_nan() && b.is_nan() {
            return f64::from_bits(0x7FF8_0000_0000_0000);
        }
        if a.is_nan() {
            return b;
        }
        if b.is_nan() {
            return a;
        }
        if a == 0.0 && b == 0.0 {
            return if take_max { 0.0 } else { -0.0 };
        }
        if take_max {
            a.max(b)
        } else {
            a.min(b)
        }
    }
    pub(crate) fn fp_class(bits: u64, double: bool) -> u64 {
        let (sign, exp, frac, qnan) = if double {
            (
                bits >> 63,
                (bits >> 52) & 0x7FF,
                bits & 0x000F_FFFF_FFFF_FFFF,
                1u64 << 51,
            )
        } else {
            (
                (bits >> 31) & 1,
                (bits >> 23) & 0xFF,
                bits & 0x007F_FFFF,
                1u64 << 22,
            )
        };
        let negative = sign != 0;
        if exp == if double { 0x7FF } else { 0xFF } {
            return if frac == 0 {
                if negative {
                    1 << 0
                } else {
                    1 << 7
                }
            } else if frac & qnan != 0 {
                1 << 9
            } else {
                1 << 8
            };
        }
        if exp == 0 {
            if frac == 0 {
                if negative {
                    1 << 3
                } else {
                    1 << 4
                }
            } else if negative {
                1 << 2
            } else {
                1 << 5
            }
        } else if negative {
            1 << 1
        } else {
            1 << 6
        }
    }
    pub(crate) fn execute_fp_load(
        &mut self,
        mem: &mut dyn MemoryOps,
        width: u8,
        rd: u8,
        rs1: u8,
        offset: i64,
    ) {
        let va = self.regs[rs1 as usize].wrapping_add(offset as u64);
        let raw = match mem.load(self, va, width as usize) {
            Ok(value) => value,
            Err(fault) => {
                let _ = self.take_trap(fault.cause, fault.tval);
                return;
            }
        };
        if width == 4 {
            self.set_fp32_bits(rd, raw as u32);
        } else {
            self.fregs[rd as usize] = raw;
        }
        self.mark_fp_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    pub(crate) fn execute_fp_store(
        &mut self,
        mem: &mut dyn MemoryOps,
        width: u8,
        rs1: u8,
        rs2: u8,
        offset: i64,
    ) {
        let va = self.regs[rs1 as usize].wrapping_add(offset as u64);
        let value = if width == 4 {
            self.fregs[rs2 as usize] & 0xFFFF_FFFF
        } else {
            self.fregs[rs2 as usize]
        };
        if let Err(fault) = mem.store(self, va, width as usize, value) {
            let _ = self.take_trap(fault.cause, fault.tval);
            return;
        }
        self.mark_fp_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    pub(crate) fn execute_fp_op(&mut self, funct7: u8, funct3: u8, rd: u8, rs1: u8, rs2: u8) {
        let is_double = funct7 & 1 != 0;
        match funct7 {
            0x00 | 0x01 => self.fp_binary(is_double, funct3, rd, rs1, rs2, 0),
            0x04 | 0x05 => self.fp_binary(is_double, funct3, rd, rs1, rs2, 1),
            0x08 | 0x09 => self.fp_binary(is_double, funct3, rd, rs1, rs2, 2),
            0x0C | 0x0D => self.fp_binary(is_double, funct3, rd, rs1, rs2, 3),
            0x2C | 0x2D => self.fp_sqrt(is_double, funct3, rd, rs1),
            0x10 | 0x11 => {
                let (a, b, sign_mask) = if is_double {
                    (
                        self.fregs[rs1 as usize],
                        self.fregs[rs2 as usize],
                        1u64 << 63,
                    )
                } else {
                    (
                        fp_math::single_bits(self.fregs[rs1 as usize]) as u64,
                        fp_math::single_bits(self.fregs[rs2 as usize]) as u64,
                        1u64 << 31,
                    )
                };
                let sign = match funct3 {
                    0 => b & sign_mask,
                    1 => (!b) & sign_mask,
                    _ => (a ^ b) & sign_mask,
                };
                let out = (a & !sign_mask) | sign;
                if is_double {
                    self.fregs[rd as usize] = out;
                } else {
                    self.set_fp32_bits(rd, out as u32);
                }
            }
            0x14 | 0x15 => {
                let take_max = funct3 != 0;
                if is_double {
                    if fp_math::is_snan_f64(self.fregs[rs1 as usize])
                        || fp_math::is_snan_f64(self.fregs[rs2 as usize])
                    {
                        self.add_fflags(fp_math::FFLAG_NV);
                    }
                    let a = f64::from_bits(self.fregs[rs1 as usize]);
                    let b = f64::from_bits(self.fregs[rs2 as usize]);
                    self.set_fp64(rd, Self::fp_minmax(a, b, take_max));
                } else {
                    let a_bits = fp_math::single_bits(self.fregs[rs1 as usize]);
                    let b_bits = fp_math::single_bits(self.fregs[rs2 as usize]);
                    if fp_math::is_snan_f32(a_bits) || fp_math::is_snan_f32(b_bits) {
                        self.add_fflags(fp_math::FFLAG_NV);
                    }
                    let a = f32::from_bits(a_bits);
                    let b = f32::from_bits(b_bits);
                    self.set_fp32(rd, Self::fp_minmax(a as f64, b as f64, take_max) as f32);
                }
            }
            0x20 => {
                let (bits, flags) =
                    fp_math::fcvt_fmt(self.fregs[rs1 as usize], true, false, funct3, self.frm());
                self.add_fflags(flags);
                self.fregs[rd as usize] = bits;
            }
            0x21 => {
                let (bits, flags) =
                    fp_math::fcvt_fmt(self.fregs[rs1 as usize], false, true, funct3, self.frm());
                self.add_fflags(flags);
                self.fregs[rd as usize] = bits;
            }
            0x50 | 0x51 => {
                let (a_nan, b_nan, a_snan, b_snan, result) = if is_double {
                    let a_bits = self.fregs[rs1 as usize];
                    let b_bits = self.fregs[rs2 as usize];
                    let a = f64::from_bits(a_bits);
                    let b = f64::from_bits(b_bits);
                    (
                        a.is_nan(),
                        b.is_nan(),
                        fp_math::is_snan_f64(a_bits),
                        fp_math::is_snan_f64(b_bits),
                        match funct3 {
                            2 => a == b,
                            1 => a < b,
                            _ => a <= b,
                        },
                    )
                } else {
                    let a_bits = fp_math::single_bits(self.fregs[rs1 as usize]);
                    let b_bits = fp_math::single_bits(self.fregs[rs2 as usize]);
                    let a = f32::from_bits(a_bits);
                    let b = f32::from_bits(b_bits);
                    (
                        a.is_nan(),
                        b.is_nan(),
                        fp_math::is_snan_f32(a_bits),
                        fp_math::is_snan_f32(b_bits),
                        match funct3 {
                            2 => a == b,
                            1 => a < b,
                            _ => a <= b,
                        },
                    )
                };
                let invalid = if funct3 == 2 {
                    a_snan || b_snan
                } else {
                    a_nan || b_nan
                };
                if invalid {
                    self.add_fflags(fp_math::FFLAG_NV);
                }
                self.set_rd(rd, result as u64);
            }
            0x60 | 0x61 => {
                let value = if is_double {
                    f64::from_bits(self.fregs[rs1 as usize])
                } else {
                    fp_math::single_value(self.fregs[rs1 as usize]) as f64
                };
                let (result, flags) = fp_math::fcvt_to_int(value, rs2, funct3, self.frm());
                self.add_fflags(flags);
                self.set_rd(rd, result);
            }
            0x68 | 0x69 => {
                let (bits, flags) = fp_math::fcvt_from_int(
                    self.regs[rs1 as usize],
                    rs2,
                    is_double,
                    funct3,
                    self.frm(),
                );
                self.add_fflags(flags);
                self.fregs[rd as usize] = bits;
            }
            0x70 => {
                if funct3 == 1 {
                    let bits = fp_math::single_bits(self.fregs[rs1 as usize]) as u64;
                    self.set_rd(rd, Self::fp_class(bits, false));
                } else {
                    let val = self.fregs[rs1 as usize] as u32 as i32 as i64 as u64;
                    self.set_rd(rd, val);
                }
            }
            0x71 => {
                if funct3 == 1 {
                    self.set_rd(rd, Self::fp_class(self.fregs[rs1 as usize], true));
                } else {
                    self.set_rd(rd, self.fregs[rs1 as usize]);
                }
            }
            0x78 => self.set_fp32_bits(rd, self.regs[rs1 as usize] as u32),
            0x79 => self.fregs[rd as usize] = self.regs[rs1 as usize],
            _ => {
                self.illegal_insn();
                return;
            }
        }
        self.mark_fp_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    pub(crate) fn execute_fp_fma(&mut self, op: FpFmaOp) {
        let FpFmaOp {
            opcode,
            funct7,
            rm,
            rd,
            rs1,
            rs2,
            rs3,
        } = op;
        let is_double = funct7 & 1 != 0;
        let frm = self.frm();
        fp_math::begin(rm, frm);
        if is_double {
            let a = fp_math::barrier(f64::from_bits(self.fregs[rs1 as usize]));
            let b = fp_math::barrier(f64::from_bits(self.fregs[rs2 as usize]));
            let c = fp_math::barrier(f64::from_bits(self.fregs[rs3 as usize]));
            let value = match opcode {
                0x43 => fp_math::barrier(fp_math::fma_f64(a, b, c)),
                0x47 => fp_math::barrier(fp_math::fma_f64(a, b, -c)),
                0x4B => fp_math::barrier(fp_math::fma_f64(-a, b, c)),
                _ => fp_math::barrier(fp_math::fma_f64(-a, b, -c)),
            };
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.fregs[rd as usize] = fp_math::canonical_f64(value).to_bits();
        } else {
            let a = fp_math::barrier(fp_math::single_value(self.fregs[rs1 as usize]));
            let b = fp_math::barrier(fp_math::single_value(self.fregs[rs2 as usize]));
            let c = fp_math::barrier(fp_math::single_value(self.fregs[rs3 as usize]));
            let value = match opcode {
                0x43 => fp_math::barrier(fp_math::fma_f32(a, b, c)),
                0x47 => fp_math::barrier(fp_math::fma_f32(a, b, -c)),
                0x4B => fp_math::barrier(fp_math::fma_f32(-a, b, c)),
                _ => fp_math::barrier(fp_math::fma_f32(-a, b, -c)),
            };
            let flags = fp_math::end();
            self.add_fflags(flags);
            self.fregs[rd as usize] = fp_math::nan_box(fp_math::canonical_f32(value).to_bits());
        }
        self.mark_fp_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
}
