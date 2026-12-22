//! T-Head XThead vendor instruction execution.

use super::*;

impl ArchState {
    /// Execute one T-Head XThead instruction (opcode `0x0B`).
    pub(crate) fn execute_thead(&mut self, mem: &mut dyn MemoryOps, raw: u32) {
        let f3 = ((raw >> 12) & 0x7) as u8;
        let rd = ((raw >> 7) & 0x1F) as u8;
        let rs1 = ((raw >> 15) & 0x1F) as u8;
        let rs2 = ((raw >> 20) & 0x1F) as u8;
        let hi6 = (raw >> 26) & 0x3F;

        match f3 {
            0 => {
                // XTheadCmo cache maintenance is a no-op for this model.
                if rd == 0 && (raw >> 25) & 0x7F <= 1 {
                    self.pc = self.pc.wrapping_add(self.insn_size);
                } else {
                    self.illegal_insn();
                }
            }
            1 => self.execute_thead_alu(raw, rd, rs1, rs2, hi6),
            2 | 3 => self.execute_thead_extract(raw, rd, rs1, f3 == 2),
            4 | 5 => self.execute_thead_mem(mem, raw, rd, rs1, rs2, f3 == 4),
            6 | 7 => self.execute_thead_fmem(mem, raw, rd, rs1, rs2, f3 == 6),
            _ => {
                let _ = self.take_trap(2, 0);
            }
        }
    }
    /// XTheadBa/Bb/Bs/CondMov/Fmv/Mac register operations.
    pub(crate) fn execute_thead_alu(&mut self, raw: u32, rd: u8, rs1: u8, rs2: u8, hi6: u32) {
        let dst = rd as usize;
        let src1 = self.regs[rs1 as usize];
        let src2 = self.regs[rs2 as usize];
        let acc = self.regs[dst];

        match hi6 {
            // th.srri (rotate right) and th.tst (bit test).
            0b000100 => {
                let shamt = (raw >> 20) & 0x3F;
                self.set_rd(rd, src1.rotate_right(shamt));
            }
            // th.srriw: 32-bit rotate right, sign-extended (the XTheadBb
            // alternate encoding of roriw). bit25 is part of its funct7 and
            // must be clear; a set bit is not a valid instruction.
            0b000101 if (raw >> 25) & 1 == 0 => {
                let shamt = (raw >> 20) & 0x1F;
                let value = (src1 as u32).rotate_right(shamt) as i32 as i64 as u64;
                self.set_rd(rd, value);
            }
            0b100010 => {
                let shamt = (raw >> 20) & 0x3F;
                self.set_rd(rd, (src1 >> shamt) & 1);
            }
            _ => {
                let funct7 = ((raw >> 25) & 0x7F) as u8;
                // These encodings fix the rs2 field to zero.
                if rs2 != 0 && matches!(funct7, 0x40..=0x43 | 0x48 | 0x50 | 0x60) {
                    self.illegal_insn();
                    return;
                }
                // th.fmv.hw.x / th.fmv.x.hw access floating-point registers.
                if matches!(funct7, 0x50 | 0x60) && !self.require_fp() {
                    return;
                }
                match funct7 {
                    0x00 => self.set_rd(rd, src1.wrapping_add(src2)),
                    0x01..=0x03 => {
                        // th.addsl{1,2,3}: shift is applied to rs2.
                        self.set_rd(rd, src1.wrapping_add(src2 << funct7));
                    }
                    0x40 => {
                        // th.tstnbz: inverted orc.b.
                        let mut out = 0u64;
                        for byte in 0..8 {
                            if (src1 >> (byte * 8)) & 0xFF == 0 {
                                out |= 0xFF << (byte * 8);
                            }
                        }
                        self.set_rd(rd, out);
                    }
                    0x41 => self.set_rd(rd, src1.swap_bytes()),
                    0x42 => self.set_rd(rd, (!src1).leading_zeros() as u64),
                    0x43 => self.set_rd(rd, src1.leading_zeros() as u64),
                    0x48 => {
                        let v = (src1 as u32).swap_bytes();
                        self.set_rd(rd, v as i32 as i64 as u64);
                    }
                    0x50 => {
                        // th.fmv.hw.x: f[rd][63:32] = rs1[31:0].
                        self.fregs[dst] =
                            (self.fregs[dst] & 0xFFFF_FFFF) | ((src1 & 0xFFFF_FFFF) << 32);
                        self.mark_fp_dirty();
                    }
                    0x60 => {
                        // th.fmv.x.hw: rd = f[rs1][63:32].
                        self.set_rd(rd, (self.fregs[rs1 as usize] >> 32) & 0xFFFF_FFFF);
                    }
                    0x10 => self.set_rd(rd, acc.wrapping_add(src1.wrapping_mul(src2))),
                    0x11 => self.set_rd(rd, acc.wrapping_sub(src1.wrapping_mul(src2))),
                    0x12 => {
                        let v = (acc as u32).wrapping_add(src1.wrapping_mul(src2) as u32);
                        self.set_rd(rd, v as i32 as i64 as u64);
                    }
                    0x13 => {
                        let v = (acc as u32).wrapping_sub(src1.wrapping_mul(src2) as u32);
                        self.set_rd(rd, v as i32 as i64 as u64);
                    }
                    0x14 => {
                        let p = (src1 as i16 as i32).wrapping_mul(src2 as i16 as i32);
                        let v = (acc as u32).wrapping_add(p as u32);
                        self.set_rd(rd, v as i32 as i64 as u64);
                    }
                    0x15 => {
                        let p = (src1 as i16 as i32).wrapping_mul(src2 as i16 as i32);
                        let v = (acc as u32).wrapping_sub(p as u32);
                        self.set_rd(rd, v as i32 as i64 as u64);
                    }
                    0x20 => {
                        // th.mveqz
                        if src2 == 0 {
                            self.set_rd(rd, src1);
                        }
                    }
                    0x21 => {
                        // th.mvnez
                        if src2 != 0 {
                            self.set_rd(rd, src1);
                        }
                    }
                    _ => {
                        self.illegal_insn();
                        return;
                    }
                }
            }
        }
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    /// th.ext / th.extu bitfield extraction.
    pub(crate) fn execute_thead_extract(&mut self, raw: u32, rd: u8, rs1: u8, signed: bool) {
        let msb = (raw >> 26) & 0x3F;
        let lsb = (raw >> 20) & 0x3F;
        if lsb > msb {
            self.illegal_insn();
            return;
        }
        let width = msb - lsb + 1;
        let mask = if width == 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let mut val = (self.regs[rs1 as usize] >> lsb) & mask;
        if signed && val & (1u64 << (width - 1)) != 0 {
            val |= !mask;
        }
        self.set_rd(rd, val);
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    pub(crate) fn thead_load_val(
        &mut self,
        mem: &mut dyn MemoryOps,
        va: u64,
        size: u64,
        signed: bool,
    ) -> Option<u64> {
        let pa = match mem.translate(self, va, mmu::AccessType::Load, size) {
            Ok(pa) => pa,
            Err(fault) => {
                let _ = self.take_trap(fault.cause, fault.tval);
                return None;
            }
        };
        let raw = match mem.phys_read_checked(self, pa, size as usize) {
            Ok(value) => value,
            Err(_) => {
                let _ = self.take_trap(5, va);
                return None;
            }
        };
        Some(match (size, signed) {
            (1, true) => raw as i8 as i64 as u64,
            (1, false) => raw & 0xFF,
            (2, true) => raw as i16 as i64 as u64,
            (2, false) => raw & 0xFFFF,
            (4, true) => raw as i32 as i64 as u64,
            (4, false) => raw & 0xFFFF_FFFF,
            _ => raw,
        })
    }
    pub(crate) fn thead_store_val(
        &mut self,
        mem: &mut dyn MemoryOps,
        va: u64,
        size: u64,
        val: u64,
    ) -> bool {
        let pa = match mem.translate(self, va, mmu::AccessType::Store, size) {
            Ok(pa) => pa,
            Err(fault) => {
                let _ = self.take_trap(fault.cause, fault.tval);
                return false;
            }
        };
        if mem
            .phys_write_checked(self, pa, size as usize, val)
            .is_err()
        {
            let _ = self.take_trap(7, va);
            return false;
        }
        true
    }
    /// XTheadMemIdx / XTheadMemPair memory operations.
    pub(crate) fn execute_thead_mem(
        &mut self,
        mem: &mut dyn MemoryOps,
        raw: u32,
        rd: u8,
        rs1: u8,
        rs2: u8,
        load: bool,
    ) {
        let hi5 = (raw >> 27) & 0x1F;
        let imm2 = (raw >> 25) & 0x3;
        let imm5 = ((((raw >> 20) & 0x1F) << 27) as i32 >> 27) as i64;
        let inc_imm = (imm5 as u64) << imm2;
        let base = self.regs[rs1 as usize];

        // Increment forms (th.ldia/ldib, th.sdia/sdib, ...).
        let inc = match hi5 {
            0x0F | 0x0D => Some((8, true)),
            0x0B | 0x09 => Some((4, true)),
            0x1B | 0x19 => Some((4, false)),
            0x07 | 0x05 => Some((2, true)),
            0x17 | 0x15 => Some((2, false)),
            0x03 | 0x01 => Some((1, true)),
            0x13 | 0x11 => Some((1, false)),
            _ => None,
        };
        if let Some((size, signed)) = inc {
            if load {
                if rs1 == rd {
                    self.illegal_insn();
                    return;
                }
                let preinc = hi5 & 0x2 == 0;
                let va = base.wrapping_add(if preinc { inc_imm } else { 0 });
                let Some(val) = self.thead_load_val(mem, va, size, signed) else {
                    return;
                };
                self.regs[rs1 as usize] = base.wrapping_add(inc_imm);
                self.set_rd(rd, val);
            } else {
                if !matches!(hi5, 0x0F | 0x0D | 0x0B | 0x09 | 0x07 | 0x05 | 0x03 | 0x01) {
                    self.illegal_insn();
                    return;
                }
                let preinc = hi5 & 0x2 == 0;
                let va = base.wrapping_add(if preinc { inc_imm } else { 0 });
                let val = self.regs[rd as usize];
                if !self.thead_store_val(mem, va, size, val) {
                    return;
                }
                self.regs[rs1 as usize] = base.wrapping_add(inc_imm);
            }
            self.pc = self.pc.wrapping_add(self.insn_size);
            return;
        }

        // Indexed forms (th.lrd/..., th.lurd/..., th.srd/..., th.surd/...).
        let idx = match hi5 {
            0x0C => Some((8, true, false)),
            0x08 => Some((4, true, false)),
            0x18 => Some((4, false, false)),
            0x04 => Some((2, true, false)),
            0x14 => Some((2, false, false)),
            0x00 => Some((1, true, false)),
            0x10 => Some((1, false, false)),
            0x0E => Some((8, true, true)),
            0x0A => Some((4, true, true)),
            0x1A => Some((4, false, true)),
            0x06 => Some((2, true, true)),
            0x16 => Some((2, false, true)),
            0x02 => Some((1, true, true)),
            0x12 => Some((1, false, true)),
            _ => None,
        };
        if let Some((size, signed, zext_offs)) = idx {
            if !load && !matches!(hi5, 0x0C | 0x08 | 0x04 | 0x00 | 0x0E | 0x0A | 0x06 | 0x02) {
                self.illegal_insn();
                return;
            }
            let offset = if zext_offs {
                self.regs[rs2 as usize] & 0xFFFF_FFFF
            } else {
                self.regs[rs2 as usize]
            };
            let va = base.wrapping_add(offset << imm2);
            if load {
                let Some(val) = self.thead_load_val(mem, va, size, signed) else {
                    return;
                };
                self.set_rd(rd, val);
            } else {
                let val = self.regs[rd as usize];
                if !self.thead_store_val(mem, va, size, val) {
                    return;
                }
            }
            self.pc = self.pc.wrapping_add(self.insn_size);
            return;
        }

        // Pair forms (th.ldd/lwd/lwud/sdd/swd). rd2 lives in bits 24:20.
        let pair_ok = if load {
            matches!(hi5, 0x1F | 0x1C | 0x1E)
        } else {
            matches!(hi5, 0x1F | 0x1C)
        };
        if !pair_ok {
            self.illegal_insn();
            return;
        }
        let (size, signed, shamt) = match hi5 {
            0x1F => (8u64, false, 4u32),
            0x1E => (4, false, 3),
            _ => (4, true, 3),
        };
        if load && (rs1 == rd || rs1 == rs2 || rd == rs2) {
            self.illegal_insn();
            return;
        }
        let imm = (imm2 as u64) << shamt;
        let va1 = base.wrapping_add(imm);
        let va2 = va1.wrapping_add(size);
        if load {
            let Some(v1) = self.thead_load_val(mem, va1, size, signed) else {
                return;
            };
            let Some(v2) = self.thead_load_val(mem, va2, size, signed) else {
                return;
            };
            self.set_rd(rd, v1);
            self.set_rd(rs2, v2);
        } else {
            let v1 = self.regs[rd as usize];
            let v2 = self.regs[rs2 as usize];
            if !self.thead_store_val(mem, va1, size, v1) {
                return;
            }
            if !self.thead_store_val(mem, va2, size, v2) {
                return;
            }
        }
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    /// XTheadFMemIdx floating-point indexed loads and stores.
    pub(crate) fn execute_thead_fmem(
        &mut self,
        mem: &mut dyn MemoryOps,
        raw: u32,
        rd: u8,
        rs1: u8,
        rs2: u8,
        load: bool,
    ) {
        let hi5 = (raw >> 27) & 0x1F;
        let imm2 = (raw >> 25) & 0x3;
        let (size, zext_offs) = match hi5 {
            0x0C => (8u64, false),
            0x08 => (4, false),
            0x0E => (8, true),
            0x0A => (4, true),
            _ => {
                self.illegal_insn();
                return;
            }
        };
        let fp_enabled = if size == 8 {
            self.require_double()
        } else {
            self.require_fp()
        };
        if !fp_enabled {
            return;
        }
        let offset = if zext_offs {
            self.regs[rs2 as usize] & 0xFFFF_FFFF
        } else {
            self.regs[rs2 as usize]
        };
        let va = self.regs[rs1 as usize].wrapping_add(offset << imm2);
        if load {
            let pa = match mem.translate(self, va, mmu::AccessType::Load, size) {
                Ok(pa) => pa,
                Err(fault) => {
                    let _ = self.take_trap(fault.cause, fault.tval);
                    return;
                }
            };
            let value = match mem.phys_read_checked(self, pa, size as usize) {
                Ok(value) => value,
                Err(_) => {
                    let _ = self.take_trap(5, va);
                    return;
                }
            };
            if size == 4 {
                self.set_fp32_bits(rd, value as u32);
            } else {
                self.fregs[rd as usize] = value;
            }
            self.mark_fp_dirty();
        } else {
            let pa = match mem.translate(self, va, mmu::AccessType::Store, size) {
                Ok(pa) => pa,
                Err(fault) => {
                    let _ = self.take_trap(fault.cause, fault.tval);
                    return;
                }
            };
            let val = if size == 4 {
                self.fregs[rd as usize] & 0xFFFF_FFFF
            } else {
                self.fregs[rd as usize]
            };
            if mem
                .phys_write_checked(self, pa, size as usize, val)
                .is_err()
            {
                let _ = self.take_trap(7, va);
                return;
            }
        }
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
}
