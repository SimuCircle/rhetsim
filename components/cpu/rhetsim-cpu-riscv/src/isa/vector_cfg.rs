//! Vector register file, masks, vtype and vstart helpers.

use super::*;

impl ArchState {
    /// Bytes per vector register.
    pub(crate) const VREG_BYTES: u64 = csr::VLEN_BITS / 8;

    pub fn vreg_read_byte(&self, reg: u8, byte: usize) -> u8 {
        let r = (reg as usize) % 32;
        let word = byte / 8;
        if word < 2 {
            ((self.vregs[r][word] >> ((byte % 8) * 8)) & 0xFF) as u8
        } else {
            0
        }
    }
    pub(crate) fn vreg_write_byte(&mut self, reg: u8, byte: usize, val: u8) {
        let r = (reg as usize) % 32;
        let word = byte / 8;
        if word < 2 {
            let shift = (byte % 8) * 8;
            self.vregs[r][word] =
                (self.vregs[r][word] & !(0xFFu64 << shift)) | ((val as u64) << shift);
        }
    }
    /// Read element `idx` of the vector register group starting at `base`.
    pub fn vreg_read_elem(&self, base: u8, idx: u64, sew: u64) -> u64 {
        self.vreg_read_elem_at(base, idx * sew, sew)
    }
    /// Read `width` bytes at `byte_off` relative to the vector register
    /// `base`. The offset may cross register boundaries; legal groups never
    /// wrap past v31, but the register index keeps the `% 32` safety net.
    pub(crate) fn vreg_read_elem_at(&self, base: u8, byte_off: u64, width: u64) -> u64 {
        let mut val = 0u64;
        for i in 0..width {
            let off = byte_off + i;
            let reg = ((u64::from(base) + off / Self::VREG_BYTES) % 32) as u8;
            let byte = (off % Self::VREG_BYTES) as usize;
            val |= u64::from(self.vreg_read_byte(reg, byte)) << (i * 8);
        }
        val
    }
    pub fn vreg_write_elem(&mut self, base: u8, idx: u64, sew: u64, val: u64) {
        self.vreg_write_elem_at(base, idx * sew, sew, val);
    }
    pub(crate) fn vreg_write_elem_at(&mut self, base: u8, byte_off: u64, width: u64, val: u64) {
        for i in 0..width {
            let off = byte_off + i;
            let reg = ((u64::from(base) + off / Self::VREG_BYTES) % 32) as u8;
            let byte = (off % Self::VREG_BYTES) as usize;
            self.vreg_write_byte(reg, byte, (val >> (i * 8)) as u8);
        }
    }
    /// Mask bit `i` (v0 bit vector layout).
    pub(crate) fn vmask_bit(&self, i: u64) -> bool {
        (self.vreg_read_byte(0, (i / 8) as usize) >> (i % 8)) & 1 != 0
    }
    /// Bit `i` of an arbitrary vector register used as a mask (bit i of the
    /// register's byte image, not element i; element layout never applies).
    pub fn vreg_mask_bit(&self, reg: u8, i: u64) -> bool {
        (self.vreg_read_byte(reg, (i / 8) as usize) >> (i % 8)) & 1 != 0
    }
    pub fn vmask_set(&mut self, reg: u8, i: u64) {
        let byte = (i / 8) as usize;
        let bit = 1u8 << (i % 8);
        let old = self.vreg_read_byte(reg, byte);
        self.vreg_write_byte(reg, byte, old | bit);
    }
    pub(crate) fn vmask_clear(&mut self, reg: u8, i: u64) {
        let byte = (i / 8) as usize;
        let bit = 1u8 << (i % 8);
        let old = self.vreg_read_byte(reg, byte);
        self.vreg_write_byte(reg, byte, old & !bit);
    }
    /// Current (sew bytes, lmul, vlmax) derived from the vtype CSR, or None
    /// when the configuration is illegal.
    /// `(sew_bytes, lmul_num, lmul_den, vlmax)`; fractional LMUL (mf2/mf4/
    /// mf8) is used by libstdc++'s vectorised locale tables.
    pub(crate) fn vector_config(&self) -> Option<(u64, u64, u64, u64)> {
        let vt = self.csr.vtype;
        if vt & (1u64 << 63) != 0 || (vt >> 8) != 0 {
            return None;
        }
        // vta/vma (bits 6/7) are accepted but deliberately not decoded:
        // an agnostic destination may be left undisturbed, and every loop
        // here writes only lanes in [vstart, vl) that pass the mask. The
        // policy is pinned by test_vector_vta_vma_policy.
        let (lmul_num, lmul_den) = match vt & 7 {
            0 => (1, 1),
            1 => (2, 1),
            2 => (4, 1),
            3 => (8, 1),
            5 => (1, 8),
            6 => (1, 4),
            7 => (1, 2),
            _ => return None,
        };
        let sew = match (vt >> 3) & 7 {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 8,
            _ => return None,
        };
        let vlmax = (csr::VLEN_BITS / (sew * 8)) * lmul_num / lmul_den;
        Some((sew, lmul_num, lmul_den, vlmax))
    }
    pub(crate) fn vector_set_vl(&mut self, raw: u32) -> bool {
        let rd = ((raw >> 7) & 0x1F) as u8;
        let rs1 = ((raw >> 15) & 0x1F) as u8;
        let rs2 = ((raw >> 20) & 0x1F) as u8;
        let (vtype, avl) = if raw & 0x8000_0000 == 0 {
            // vsetvli rd, rs1, vtypei
            (
                ((raw >> 20) & 0x7FF) as u64,
                if rs1 != 0 {
                    self.regs[rs1 as usize]
                } else {
                    u64::MAX
                },
            )
        } else if raw & 0x4000_0000 != 0 {
            // vsetivli rd, uimm, vtypei: bits 29:20 hold the 10-bit vtype
            // immediate and the rs1 field holds the AVL immediate.
            (((raw >> 20) & 0x3FF) as u64, rs1 as u64)
        } else {
            // vsetvl rd, rs1, rs2
            (
                self.regs[rs2 as usize],
                if rs1 != 0 {
                    self.regs[rs1 as usize]
                } else {
                    u64::MAX
                },
            )
        };
        let vtype = vtype & !(1u64 << 63);
        let (lmul_num, lmul_den) = match vtype & 7 {
            0 => (1, 1),
            1 => (2, 1),
            2 => (4, 1),
            3 => (8, 1),
            5 => (1, 8),
            6 => (1, 4),
            7 => (1, 2),
            _ => (0, 1),
        };
        let legal = lmul_num != 0 && ((vtype >> 3) & 7) <= 3 && (vtype >> 8) == 0;
        if legal {
            self.csr.vtype = vtype;
            let sew = 1u64 << ((vtype >> 3) & 7);
            let vlmax = (csr::VLEN_BITS / (sew * 8)) * lmul_num / lmul_den;
            self.csr.vl = avl.min(vlmax);
        } else {
            self.csr.vtype = 1u64 << 63;
            self.csr.vl = 0;
        }
        self.csr.vstart = 0;
        let vl = self.csr.vl;
        self.set_rd(rd, vl);
        self.mark_vector_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
        true
    }
    /// Vector instructions are illegal unless the CPU profile implements V
    /// and `mstatus.VS` is On. The kernel sets VS to Initial and retries
    /// after seeing the trap.
    pub(crate) fn require_vector(&mut self) -> bool {
        if !self.cpu_type.has_vector()
            || !self.csr.has_extension_bit(21)
            || self.csr.mstatus & csr::MSTATUS_VS_MASK == 0
        {
            self.illegal_insn();
            false
        } else {
            true
        }
    }
    /// Mark the vector state dirty whenever an instruction modifies it.
    pub(crate) fn mark_vector_dirty(&mut self) {
        self.csr.mstatus = (self.csr.mstatus & !csr::MSTATUS_VS_MASK) | csr::MSTATUS_VS_DIRTY;
    }
    /// Current vector fixed-point rounding mode (VCSR.vxrm).
    pub(crate) fn vxrm(&self) -> u8 {
        ((self.csr.vcsr >> 1) & 3) as u8
    }
    /// Sticky fixed-point saturation flag (VCSR.vxsat).
    pub(crate) fn set_vxsat(&mut self) {
        self.csr.vcsr |= 1;
    }
    /// Apply the VXRM rounding increment before an unsigned right shift.
    pub(crate) fn round_u128(value: u128, shift: u32, vxrm: u8) -> u128 {
        if shift == 0 {
            return value;
        }
        let lsb = 1u128 << shift;
        let half = lsb >> 1;
        match vxrm {
            0 => value.wrapping_add(half), // RNU
            1 => {
                // RNE: round up on a tie only when the kept LSB is odd.
                if value & half != 0 && (value & (half - 1) != 0 || value & lsb != 0) {
                    value.wrapping_add(lsb)
                } else {
                    value
                }
            }
            2 => value, // RDN
            _ => {
                // ROD: jam the shifted-out bits into the kept LSB.
                if value & (lsb - 1) != 0 {
                    value | lsb
                } else {
                    value
                }
            }
        }
    }
    /// Signed variant of [`Self::round_u128`], operating on the two's
    /// complement bit pattern like Spike's `INT_ROUNDING`.
    pub(crate) fn round_i128(value: i128, shift: u32, vxrm: u8) -> i128 {
        Self::round_u128(value as u128, shift, vxrm) as i128
    }
}
