//! AArch64 instruction decoding (core integer subset)

mod fp_simd;
mod instruction;
mod integer;
mod memory;
mod system;

pub use instruction::*;

fn rd(insn: u32) -> u8 {
    (insn & 0x1F) as u8
}
fn rn(insn: u32) -> u8 {
    ((insn >> 5) & 0x1F) as u8
}
fn rm(insn: u32) -> u8 {
    ((insn >> 16) & 0x1F) as u8
}
fn rt2(insn: u32) -> u8 {
    ((insn >> 10) & 0x1F) as u8
}
fn sf(insn: u32) -> bool {
    insn >> 31 != 0
}

fn decode_shift(sh: u32) -> ShiftType {
    match sh & 3 {
        0 => ShiftType::Lsl,
        1 => ShiftType::Lsr,
        2 => ShiftType::Asr,
        3 => ShiftType::Ror,
        _ => unreachable!(),
    }
}

fn decode_cond(c: u32) -> Cond {
    match c & 0xF {
        0x0 => Cond::Eq,
        0x1 => Cond::Ne,
        0x2 => Cond::Cs,
        0x3 => Cond::Cc,
        0x4 => Cond::Mi,
        0x5 => Cond::Pl,
        0x6 => Cond::Vs,
        0x7 => Cond::Vc,
        0x8 => Cond::Hi,
        0x9 => Cond::Ls,
        0xA => Cond::Ge,
        0xB => Cond::Lt,
        0xC => Cond::Gt,
        0xD => Cond::Le,
        0xE => Cond::Al,
        0xF => Cond::Nv,
        _ => unreachable!(),
    }
}

fn sign_extend(val: u32, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val as u64 as i64) << shift) >> shift
}

fn decode_extend(option: u32) -> Option<ExtendType> {
    Some(match option & 7 {
        0 => ExtendType::Uxtb,
        1 => ExtendType::Uxth,
        2 => ExtendType::Uxtw,
        3 => ExtendType::Uxtx,
        4 => ExtendType::Sxtb,
        5 => ExtendType::Sxth,
        6 => ExtendType::Sxtw,
        7 => ExtendType::Sxtx,
        _ => return None,
    })
}

fn load_store_kind(size: u32, opc: u32) -> Option<LoadStoreKind> {
    Some(match (size, opc) {
        (3, 0) => LoadStoreKind::Str64,
        (3, 1) => LoadStoreKind::Ldr64,
        (2, 0) => LoadStoreKind::Str32,
        (2, 1) => LoadStoreKind::Ldr32,
        (2, 2) => LoadStoreKind::Ldrsw,
        (0, 0) => LoadStoreKind::Strb,
        (0, 1) => LoadStoreKind::Ldrb,
        (0, 2) => LoadStoreKind::Ldrsb64,
        (0, 3) => LoadStoreKind::Ldrsb32,
        (1, 0) => LoadStoreKind::Strh,
        (1, 1) => LoadStoreKind::Ldrh,
        (1, 2) => LoadStoreKind::Ldrsh64,
        (1, 3) => LoadStoreKind::Ldrsh32,
        _ => return None,
    })
}

fn load_store_scale_bits(kind: LoadStoreKind) -> u8 {
    match kind {
        LoadStoreKind::Ldr64 | LoadStoreKind::Str64 => 3,
        LoadStoreKind::Ldr32 | LoadStoreKind::Str32 | LoadStoreKind::Ldrsw => 2,
        LoadStoreKind::Ldrh
        | LoadStoreKind::Strh
        | LoadStoreKind::Ldrsh64
        | LoadStoreKind::Ldrsh32 => 1,
        LoadStoreKind::Ldrb
        | LoadStoreKind::Strb
        | LoadStoreKind::Ldrsb64
        | LoadStoreKind::Ldrsb32 => 0,
    }
}

fn decode_bitmask_imm(sf: bool, n: u32, immr: u32, imms: u32) -> Option<u64> {
    if !sf && n != 0 {
        return None;
    }
    let len = if n != 0 {
        6
    } else {
        let combined = u64::from((!imms) & 0x3F);
        if combined == 0 {
            return None;
        }
        63 - combined.leading_zeros()
    };
    if len == 0 {
        return None;
    }
    let size = 1u32 << len;
    if !sf && size > 32 {
        return None;
    }
    let levels = size - 1;
    let s = imms & levels;
    let r = immr & levels;
    if s == levels {
        return None;
    }
    let welem: u64 = (1u64 << (s + 1)) - 1;
    let size_mask = if size == 64 {
        u64::MAX
    } else {
        (1u64 << size) - 1
    };
    let rotated = if r == 0 {
        welem
    } else {
        (welem >> r) | (welem << (size - r))
    } & size_mask;
    let mut result = 0u64;
    let mut pos = 0;
    while pos < 64 {
        result |= rotated << pos;
        pos += size;
    }
    if !sf {
        result &= 0xFFFF_FFFF;
    }
    Some(result)
}

/// Decode one AArch64 instruction word.
pub fn decode(insn: u32) -> Instruction {
    if let Some(decoded) = system::decode_branches(insn) {
        return decoded;
    }
    if let Some(decoded) = system::decode_system(insn) {
        return decoded;
    }
    if let Some(decoded) = fp_simd::decode_scalar_fp(insn) {
        return decoded;
    }
    if let Some(decoded) = system::decode_address(insn) {
        return decoded;
    }
    if let Some(decoded) = integer::decode_immediate(insn) {
        return decoded;
    }
    if let Some(decoded) = memory::decode_exclusive_atomics(insn) {
        return decoded;
    }
    if let Some(decoded) = memory::decode_load_store(insn) {
        return decoded;
    }
    if let Some(decoded) = fp_simd::decode_simd(insn) {
        return decoded;
    }
    if let Some(decoded) = integer::decode_register(insn) {
        return decoded;
    }
    Instruction::Unknown(insn)
}
