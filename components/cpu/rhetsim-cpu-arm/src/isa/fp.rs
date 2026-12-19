//! Scalar FP and Advanced SIMD helper semantics.

use crate::isa::arch::FpSimdState;
use crate::isa::decode::{FpOp, FpRound, VecOp};

pub(crate) fn fp_mask(dp: bool) -> u64 {
    if dp {
        u64::MAX
    } else {
        0xFFFF_FFFF
    }
}

pub(crate) fn fp_read(f: &FpSimdState, reg: u8, dp: bool) -> u64 {
    f.v[reg as usize][0] & fp_mask(dp)
}

pub(crate) fn fp_write(f: &mut FpSimdState, reg: u8, dp: bool, bits: u64) {
    f.v[reg as usize] = [bits & fp_mask(dp), 0];
}

pub(crate) fn vec_bits(f: &FpSimdState, reg: u8) -> u128 {
    (u128::from(f.v[reg as usize][1]) << 64) | u128::from(f.v[reg as usize][0])
}

pub(crate) fn set_vec_bits(f: &mut FpSimdState, reg: u8, bits: u128) {
    f.v[reg as usize] = [bits as u64, (bits >> 64) as u64];
}

pub(crate) fn vec_lane(f: &FpSimdState, reg: u8, size: u8, lane: u64) -> u64 {
    let width = 8u32 * u32::from(1u8 << size);
    let shift = lane * u64::from(width);
    let mask = if width == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << width) - 1
    };
    ((vec_bits(f, reg) >> shift) & mask) as u64
}

pub(crate) fn write_lane(bits: &mut u128, lane: usize, width: u32, value: u64) {
    let shift = lane * width as usize;
    let mask: u128 = if width == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << width) - 1
    };
    *bits = (*bits & !(mask << shift)) | ((u128::from(value) & mask) << shift);
}

pub(crate) fn fp_expand_imm(imm8: u8, dp: bool) -> u64 {
    let sign = u64::from((imm8 >> 7) & 1);
    let b6 = u64::from((imm8 >> 6) & 1);
    let low_exp = u64::from((imm8 >> 4) & 3);
    let frac = u64::from(imm8 & 0xF);
    if dp {
        let exp = ((!b6) & 1) << 10;
        let mut rep = 0u64;
        for _ in 0..8 {
            rep = (rep << 1) | (b6 & 1);
        }
        let exponent = exp | (rep << 2) | low_exp;
        (sign << 63) | (exponent << 52) | (frac << 48)
    } else {
        let rep = if b6 != 0 { 0b11111 } else { 0 };
        let exponent = (((!b6) & 1) << 7) | (rep << 2) | low_exp;
        (sign << 31) | (exponent << 23) | (frac << 19)
    }
}

fn round_nearest_even(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let t = x.trunc();
    let frac = (x - t).abs();
    if frac > 0.5 || (frac == 0.5 && t % 2.0 != 0.0) {
        t + x.signum()
    } else {
        t
    }
}

fn round_mode(x: f64, mode: FpRound) -> f64 {
    match mode {
        FpRound::NearestEven => round_nearest_even(x),
        FpRound::Away => x.round(),
        FpRound::PlusInf => x.ceil(),
        FpRound::MinusInf => x.floor(),
        FpRound::Zero => x.trunc(),
    }
}

fn fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a > b || (a == b && !a.is_sign_negative() && b.is_sign_negative()) {
        a
    } else {
        b
    }
}

fn fmin(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a < b || (a == b && a.is_sign_negative() && !b.is_sign_negative()) {
        a
    } else {
        b
    }
}

fn binary_f64(op: FpOp, a: f64, b: f64) -> f64 {
    match op {
        FpOp::Add => a + b,
        FpOp::Sub => a - b,
        FpOp::Mul => a * b,
        FpOp::Div => a / b,
        FpOp::Nmul => -(a * b),
        FpOp::Max | FpOp::MaxNm => fmax(a, b),
        FpOp::Min | FpOp::MinNm => fmin(a, b),
        _ => a,
    }
}

pub(crate) fn fp_binary(op: FpOp, dp: bool, a: u64, b: u64) -> u64 {
    if dp {
        binary_f64(op, f64::from_bits(a), f64::from_bits(b)).to_bits()
    } else {
        let result = binary_f64(
            op,
            f64::from(f32::from_bits(a as u32)),
            f64::from(f32::from_bits(b as u32)),
        ) as f32;
        u64::from(result.to_bits())
    }
}

pub(crate) fn fp_fma(dp: bool, rn: u64, rm: u64, ra: u64, negate: bool, subtract: bool) -> u64 {
    if dp {
        let a = f64::from_bits(rn);
        let b = f64::from_bits(rm);
        let c = f64::from_bits(ra);
        let result = if subtract { c - a * b } else { c + a * b };
        let result = if negate { -result } else { result };
        result.to_bits()
    } else {
        let a = f32::from_bits(rn as u32);
        let b = f32::from_bits(rm as u32);
        let c = f32::from_bits(ra as u32);
        let result = if subtract { c - a * b } else { c + a * b };
        let result = if negate { -result } else { result };
        u64::from(result.to_bits())
    }
}

pub(crate) fn fp_unary(op: FpOp, dp: bool, a: u64, fpcr: u64) -> u64 {
    let mode = match (fpcr >> 22) & 3 {
        0 => FpRound::NearestEven,
        1 => FpRound::PlusInf,
        2 => FpRound::MinusInf,
        _ => FpRound::Zero,
    };
    match op {
        FpOp::Abs => a & if dp { !(1u64 << 63) } else { !(1u64 << 31) },
        FpOp::Neg => a ^ if dp { 1u64 << 63 } else { 1u64 << 31 },
        FpOp::Sqrt => {
            if dp {
                f64::from_bits(a).sqrt().to_bits()
            } else {
                u64::from(f32::from_bits(a as u32).sqrt().to_bits())
            }
        }
        FpOp::RoundA | FpOp::RoundZ | FpOp::RoundM | FpOp::RoundP | FpOp::RoundN | FpOp::RoundI => {
            let real_mode = match op {
                FpOp::RoundA => FpRound::Away,
                FpOp::RoundZ => FpRound::Zero,
                FpOp::RoundM => FpRound::MinusInf,
                FpOp::RoundP => FpRound::PlusInf,
                FpOp::RoundN => FpRound::NearestEven,
                FpOp::RoundI => mode,
                _ => unreachable!(),
            };
            if dp {
                round_mode(f64::from_bits(a), real_mode).to_bits()
            } else {
                u64::from(
                    (round_mode(f64::from(f32::from_bits(a as u32)), real_mode) as f32).to_bits(),
                )
            }
        }
        _ => a,
    }
}

pub(crate) fn fp_compare(dp: bool, a: u64, b: u64) -> u32 {
    let (unordered, equal, less, greater) = if dp {
        let x = f64::from_bits(a);
        let y = f64::from_bits(b);
        (x.is_nan() || y.is_nan(), x == y, x < y, x > y)
    } else {
        let x = f32::from_bits(a as u32);
        let y = f32::from_bits(b as u32);
        (x.is_nan() || y.is_nan(), x == y, x < y, x > y)
    };
    if unordered {
        0x3000_0000
    } else if equal {
        0x6000_0000
    } else if less {
        0x8000_0000
    } else if greater {
        0x2000_0000
    } else {
        0x6000_0000
    }
}

pub(crate) fn fp_cvt_precision(to_double: bool, bits: u64) -> u64 {
    if to_double {
        f64::from(f32::from_bits(bits as u32)).to_bits()
    } else {
        u64::from((f64::from_bits(bits) as f32).to_bits())
    }
}

pub(crate) fn fp_cvt_int(dp: bool, a: u64, sf: bool, unsigned: bool, round: FpRound) -> u64 {
    let value = if dp {
        round_mode(f64::from_bits(a), round)
    } else {
        round_mode(f64::from(f32::from_bits(a as u32)), round)
    };
    if unsigned {
        if value.is_nan() || value <= 0.0 {
            0u64
        } else if sf {
            if value >= u64::MAX as f64 {
                u64::MAX
            } else {
                value as u64
            }
        } else if value >= u32::MAX as f64 {
            u64::from(u32::MAX)
        } else {
            value as u32 as u64
        }
    } else if sf {
        (value as i64) as u64
    } else {
        ((value as i32) as i64) as u64
    }
}

pub(crate) fn fp_cvt_from_int(dp: bool, value: u64, sf: bool, unsigned: bool) -> u64 {
    if unsigned {
        let v = if sf { value } else { value & 0xFFFF_FFFF };
        if dp {
            (v as f64).to_bits()
        } else {
            u64::from((v as f32).to_bits())
        }
    } else {
        let v = if sf {
            value as i64
        } else {
            (value as u32 as i32) as i64
        };
        if dp {
            (v as f64).to_bits()
        } else {
            u64::from((v as f32).to_bits())
        }
    }
}

pub(crate) fn vec_movi(q: bool, imm8: u8, cmode: u8, op: bool) -> Option<(u128, bool)> {
    let width_bits: u32 = if q { 128 } else { 64 };
    let mut result = 0u128;
    if cmode == 0xE {
        if op {
            return Some((0, true));
        }
        for byte in 0..(width_bits / 8) {
            result |= u128::from(imm8) << (byte * 8);
        }
        return Some((result, false));
    }
    let (lane_width, shift) = match cmode {
        0x0 | 0x2 | 0x4 | 0x6 => (32u32, (cmode >> 1) * 8),
        0x8 | 0xA => (16u32, ((cmode - 8) >> 1) * 8),
        _ => return None,
    };
    let lane_mask: u128 = (1u128 << lane_width) - 1;
    let lane_value = (u128::from(imm8) << shift) & lane_mask;
    let lanes = width_bits / lane_width;
    for lane in 0..lanes {
        result |= lane_value << (lane * lane_width);
    }
    Some((result, false))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn vec_bin(
    _f: &FpSimdState,
    op: VecOp,
    size: u8,
    q: bool,
    accum: u128,
    a: u128,
    b: u128,
) -> u128 {
    let width_bits: u32 = if q { 128 } else { 64 };
    let total_bits = width_bits;
    match op {
        VecOp::And => (a & b) & mask_u128(total_bits),
        VecOp::Orr => (a | b) & mask_u128(total_bits),
        VecOp::Eor => (a ^ b) & mask_u128(total_bits),
        VecOp::Add | VecOp::Sub | VecOp::Mul | VecOp::Mla | VecOp::Mls => {
            let lane_width = 8u32 << size;
            let lanes = total_bits / lane_width;
            let lane_mask = mask_u128(lane_width);
            let mut out = 0u128;
            for lane in 0..lanes {
                let shift = lane * lane_width;
                let av = ((a >> shift) & lane_mask) as u64;
                let bv = ((b >> shift) & lane_mask) as u64;
                let acc = ((accum >> shift) & lane_mask) as u64;
                let rv = match op {
                    VecOp::Add => av.wrapping_add(bv),
                    VecOp::Sub => av.wrapping_sub(bv),
                    VecOp::Mul => av.wrapping_mul(bv),
                    VecOp::Mla => acc.wrapping_add(av.wrapping_mul(bv)),
                    VecOp::Mls => acc.wrapping_sub(av.wrapping_mul(bv)),
                    _ => unreachable!(),
                };
                out |= (u128::from(rv) & lane_mask) << shift;
            }
            out
        }
        _ => {
            let dp = size != 0;
            let elem_bits = if dp { 64u32 } else { 32u32 };
            let lanes = total_bits / elem_bits;
            let mut out = 0u128;
            for lane in 0..lanes {
                let shift = lane * elem_bits;
                let mask = if dp {
                    u128::from(u64::MAX)
                } else {
                    u128::from(u32::MAX)
                };
                let av = ((a >> shift) & mask) as u64;
                let bv = ((b >> shift) & mask) as u64;
                let fp_op = match op {
                    VecOp::FAdd => FpOp::Add,
                    VecOp::FSub => FpOp::Sub,
                    VecOp::FMul => FpOp::Mul,
                    VecOp::FDiv => FpOp::Div,
                    VecOp::FMax => FpOp::Max,
                    VecOp::FMin => FpOp::Min,
                    VecOp::FMaxNm => FpOp::MaxNm,
                    VecOp::FMinNm => FpOp::MinNm,
                    _ => FpOp::Add,
                };
                let acc = ((accum >> shift) & mask) as u64;
                let rv = if matches!(op, VecOp::Fmla | VecOp::Fmls) {
                    let prod = fp_binary(FpOp::Mul, dp, av, bv);
                    if op == VecOp::Fmls {
                        fp_binary(FpOp::Sub, dp, acc, prod)
                    } else {
                        fp_binary(FpOp::Add, dp, acc, prod)
                    }
                } else {
                    fp_binary(fp_op, dp, av, bv)
                };
                out |= (u128::from(rv) & mask) << shift;
            }
            out
        }
    }
}

pub(crate) fn mask_u128(bits: u32) -> u128 {
    if bits >= 128 {
        u128::MAX
    } else {
        (1u128 << bits) - 1
    }
}

pub(crate) fn dup_element(f: &FpSimdState, q: bool, src: u8, size: u8, lane: u8) -> u128 {
    let value = vec_lane(f, src, size, u64::from(lane));
    let lane_width = 8u32 << size;
    let total_bits: u32 = if q { 128 } else { 64 };
    let lanes = total_bits / lane_width;
    let mut out = 0u128;
    for i in 0..lanes {
        write_lane(&mut out, i as usize, lane_width, value);
    }
    out
}

pub(crate) fn dup_general(q: bool, value: u64, size: u8) -> u128 {
    let lane_width = 8u32 << size;
    let total_bits: u32 = if q { 128 } else { 64 };
    let lanes = total_bits / lane_width;
    let mut out = 0u128;
    for i in 0..lanes {
        write_lane(&mut out, i as usize, lane_width, value);
    }
    out
}
