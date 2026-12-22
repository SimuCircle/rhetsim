//! Scalar bit-manipulation instruction execution.

use super::*;
use crate::isa::profile::IsaExtensions;

const ZBA_ONLY: &[IsaExtensions] = &[IsaExtensions::ZBA];
const ZBB_ONLY: &[IsaExtensions] = &[IsaExtensions::ZBB];
const ZBC_ONLY: &[IsaExtensions] = &[IsaExtensions::ZBC];
const ZBC_OR_ZBKC: &[IsaExtensions] = &[IsaExtensions::ZBC, IsaExtensions::ZBKC];
const ZBS_ONLY: &[IsaExtensions] = &[IsaExtensions::ZBS];

/// Extensions that implement a register-register bitmanip encoding.
pub(crate) fn bitmanip_reg_requirements(
    opcode: u8,
    funct7: u8,
    funct3: u8,
) -> Option<&'static [IsaExtensions]> {
    match (opcode, funct7, funct3) {
        (0x33, 0x10, 2 | 4 | 6) => Some(ZBA_ONLY),
        (0x3B, 0x04, 0) | (0x3B, 0x10, 2 | 4 | 6) => Some(ZBA_ONLY),
        (0x33, 0x20, 4 | 6 | 7) => Some(ZBB_ONLY),
        (0x33, 0x05, 4..=7) => Some(ZBB_ONLY),
        (0x33, 0x30, 1 | 5) => Some(ZBB_ONLY),
        (0x3B, 0x04, 4) => Some(ZBB_ONLY),
        (0x3B, 0x30, 1 | 5) => Some(ZBB_ONLY),
        (0x33, 0x05, 1 | 2) => Some(ZBC_ONLY),
        (0x33, 0x05, 3) => Some(ZBC_OR_ZBKC),
        (0x33, 0x14 | 0x24 | 0x34, 1) => Some(ZBS_ONLY),
        (0x33, 0x24, 5) => Some(ZBS_ONLY),
        _ => None,
    }
}

/// Extensions that implement an immediate bitmanip encoding.
pub(crate) fn bitmanip_imm_requirements(
    opcode: u8,
    funct3: u8,
    funct12: u16,
) -> Option<&'static [IsaExtensions]> {
    match (opcode, funct3, funct12) {
        (0x13, 5, 0x6B8 | 0x287) => Some(ZBB_ONLY),
        (0x13, 5, f) if (0x600..0x640).contains(&f) => Some(ZBB_ONLY),
        (0x13, 5, f) if (0x480..0x4C0).contains(&f) => Some(ZBS_ONLY),
        (0x1B, 1, 0x600..=0x602) => Some(ZBB_ONLY),
        (0x1B, 1, f) if f >> 5 == 0x04 || f >> 5 == 0x05 => Some(ZBA_ONLY),
        (0x1B, 5, f) if (0x600..0x640).contains(&f) => Some(ZBB_ONLY),
        (0x13, 1, 0x600..=0x602 | 0x604 | 0x605) => Some(ZBB_ONLY),
        (0x13, 1, f) if (0x280..0x2C0).contains(&f) => Some(ZBS_ONLY),
        (0x13, 1, f) if (0x480..0x4C0).contains(&f) => Some(ZBS_ONLY),
        (0x13, 1, f) if (0x680..0x6C0).contains(&f) => Some(ZBS_ONLY),
        _ => None,
    }
}

impl ArchState {
    /// Whether any implementation of `requirements` is present in the
    /// active profile and enabled by `misa.B` where applicable.
    pub(crate) fn bitmanip_enabled(&self, requirements: &[IsaExtensions]) -> bool {
        let profile = self.cpu_type.profile();
        if !requirements
            .iter()
            .any(|extension| profile.implemented.contains(*extension))
        {
            return false;
        }
        let part_of_b = requirements.iter().any(|ext| {
            matches!(
                *ext,
                IsaExtensions::ZBA | IsaExtensions::ZBB | IsaExtensions::ZBS
            )
        });
        // Profiles that expose misa.B (all of Zba+Zbb+Zbs) gate those
        // instructions on the writable B bit. U74 has Zba+Zbb without Zbs and
        // therefore no B bit in misa; its instructions stay enabled.
        !(part_of_b && profile.misa() & (1 << 1) != 0 && !self.csr.has_extension_bit(1))
    }
    pub(crate) fn execute_bitmanip(
        &mut self,
        opcode: u8,
        funct7: u8,
        funct3: u8,
        rd: u8,
        rs1: u8,
        rs2: u8,
    ) {
        let Some(requirement) = bitmanip_reg_requirements(opcode, funct7, funct3) else {
            let _ = self.illegal_insn();
            return;
        };
        if !self.bitmanip_enabled(requirement) {
            let _ = self.illegal_insn();
            return;
        }
        let a = self.regs[rs1 as usize];
        let b = self.regs[rs2 as usize];
        let value = match (opcode, funct7, funct3) {
            (0x33, 0x10, 2) => a.wrapping_shl(1).wrapping_add(b),
            (0x33, 0x10, 4) => a.wrapping_shl(2).wrapping_add(b),
            (0x33, 0x10, 6) => a.wrapping_shl(3).wrapping_add(b),
            (0x33, 0x20, 4) => !(a ^ b),
            (0x33, 0x20, 6) => a | !b,
            (0x33, 0x20, 7) => a & !b,
            (0x33, 0x05, 1) => Self::clmul(a, b).0,
            (0x33, 0x05, 2) => {
                let (lo, hi) = Self::clmul(a, b);
                (lo >> 63) | (hi << 1)
            }
            (0x33, 0x05, 3) => Self::clmul(a, b).1,
            (0x33, 0x05, 4) => (a as i64).min(b as i64) as u64,
            (0x33, 0x05, 5) => a.min(b),
            (0x33, 0x05, 6) => (a as i64).max(b as i64) as u64,
            (0x33, 0x05, 7) => a.max(b),
            (0x33, 0x14, 1) => a | (1u64 << (b & 63)),
            (0x33, 0x24, 1) => a & !(1u64 << (b & 63)),
            (0x33, 0x24, 5) => (a >> (b & 63)) & 1,
            (0x33, 0x34, 1) => a ^ (1u64 << (b & 63)),
            (0x33, 0x30, 1) => a.rotate_left((b & 63) as u32),
            (0x33, 0x30, 5) => a.rotate_right((b & 63) as u32),
            (0x3B, 0x04, 0) => (a as u32 as u64).wrapping_add(b),
            (0x3B, 0x04, 4) => a & 0xFFFF,
            (0x3B, 0x10, 2) => (a as u32 as u64).wrapping_shl(1).wrapping_add(b),
            (0x3B, 0x10, 4) => (a as u32 as u64).wrapping_shl(2).wrapping_add(b),
            (0x3B, 0x10, 6) => (a as u32 as u64).wrapping_shl(3).wrapping_add(b),
            (0x3B, 0x30, 1) => (a as u32).rotate_left((b & 31) as u32) as i32 as i64 as u64,
            (0x3B, 0x30, 5) => (a as u32).rotate_right((b & 31) as u32) as i32 as i64 as u64,
            _ => {
                self.illegal_insn();
                return;
            }
        };
        self.set_rd(rd, value);
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
    pub fn clmul(a: u64, b: u64) -> (u64, u64) {
        let mut lo = 0u64;
        let mut hi = 0u64;
        for i in 0..64 {
            if (b >> i) & 1 != 0 {
                lo ^= a << i;
                if i != 0 {
                    hi ^= a >> (64 - i);
                }
            }
        }
        (lo, hi)
    }
    pub(crate) fn execute_bitmanip_imm(
        &mut self,
        opcode: u8,
        funct3: u8,
        rd: u8,
        rs1: u8,
        funct12: u16,
    ) {
        let Some(requirement) = bitmanip_imm_requirements(opcode, funct3, funct12) else {
            let _ = self.illegal_insn();
            return;
        };
        if !self.bitmanip_enabled(requirement) {
            let _ = self.illegal_insn();
            return;
        }
        let a = self.regs[rs1 as usize];
        let value = if opcode == 0x13 && funct3 == 5 {
            match funct12 {
                0x6B8 => a.swap_bytes(),
                0x287 => {
                    let mut out = 0u64;
                    for (i, byte) in a.to_le_bytes().iter().enumerate() {
                        if *byte != 0 {
                            out |= 0xFFu64 << (i * 8);
                        }
                    }
                    out
                }
                f if (0x600..0x640).contains(&f) => a.rotate_right((f & 0x3F) as u32),
                f if (0x480..0x4C0).contains(&f) => (a >> (f & 0x3F)) & 1,
                _ => {
                    self.illegal_insn();
                    return;
                }
            }
        } else if opcode == 0x1B && funct3 == 1 {
            match funct12 {
                0x600 => (a as u32).leading_zeros() as u64,
                0x601 => (a as u32).trailing_zeros() as u64,
                0x602 => (a as u32).count_ones() as u64,
                f if f >> 5 == 0x04 || f >> 5 == 0x05 => (a as u32 as u64) << (f & 0x3F),
                _ => {
                    self.illegal_insn();
                    return;
                }
            }
        } else if opcode == 0x1B && funct3 == 5 {
            if !(0x600..0x640).contains(&funct12) {
                self.illegal_insn();
                return;
            }
            (a as u32).rotate_right((funct12 & 0x1F) as u32) as i32 as i64 as u64
        } else if opcode == 0x13 && funct3 == 1 {
            match funct12 {
                0x600 => a.leading_zeros() as u64,
                0x601 => a.trailing_zeros() as u64,
                0x602 => a.count_ones() as u64,
                0x604 => a as i8 as i64 as u64,
                0x605 => a as i16 as i64 as u64,
                f if (0x280..0x2C0).contains(&f) => a | (1u64 << (f & 0x3F)),
                f if (0x480..0x4C0).contains(&f) => a & !(1u64 << (f & 0x3F)),
                f if (0x680..0x6C0).contains(&f) => a ^ (1u64 << (f & 0x3F)),
                _ => {
                    self.illegal_insn();
                    return;
                }
            }
        } else {
            self.illegal_insn();
            return;
        };
        self.set_rd(rd, value);
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
}
