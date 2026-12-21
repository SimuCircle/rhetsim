//! Runtime helpers called from JIT-generated code.

use crate::cpu::ops::lse_lock;
use crate::cpu::state::ArmCpu;
use crate::isa::atomic::{apply_atomic, size_mask};
use crate::isa::decode::{AtomicOp, FpOp, FpRound, VecOp};
use crate::isa::fp::{
    dup_element, dup_general, fp_binary, fp_compare, fp_cvt_from_int, fp_cvt_int, fp_cvt_precision,
    fp_expand_imm, fp_fma, fp_read, fp_unary, fp_write, set_vec_bits, vec_bin, vec_bits, vec_movi,
};
use crate::isa::mmu::{AccessFault, AccessType};
use rhetsim_tcg::runtime::HelperContext;

pub(super) extern "C" fn arm_helper_sdiv(a: u64, b: u64) -> u64 {
    if b == 0 {
        0
    } else {
        (a as i64).wrapping_div(b as i64) as u64
    }
}

pub(super) extern "C" fn arm_helper_udiv(a: u64, b: u64) -> u64 {
    a.checked_div(b).unwrap_or(0)
}

pub(super) const FP_HELPER_FP3: u64 = 1;
pub(super) const FP_HELPER_FP1: u64 = 2;
pub(super) const FP_HELPER_MOV_REG: u64 = 3;
pub(super) const FP_HELPER_MOV_IMM: u64 = 4;
pub(super) const FP_HELPER_CVT_PRECISION: u64 = 5;
pub(super) const FP_HELPER_MOV_GPR: u64 = 6;
pub(super) const FP_HELPER_CVT_INT: u64 = 7;
pub(super) const FP_HELPER_CVT_FP: u64 = 8;
pub(super) const FP_HELPER_COMPARE: u64 = 9;
pub(super) const FP_HELPER_CSEL: u64 = 10;
pub(super) const FP_HELPER_VEC_BIN: u64 = 11;
pub(super) const FP_HELPER_VEC_MOVI: u64 = 12;
pub(super) const FP_HELPER_DUP_ELEMENT: u64 = 13;
pub(super) const FP_HELPER_DUP_GENERAL: u64 = 14;
pub(super) const FP_HELPER_SET_REG: u64 = 15;
pub(super) const FP_HELPER_GET_REG: u64 = 16;
pub(super) const FP_HELPER_ATOMIC: u64 = 17;
pub(super) const FP_HELPER_CAS: u64 = 18;
pub(super) const FP_HELPER_DC_ZVA: u64 = 19;
pub(super) const FP_HELPER_FP_FMA: u64 = 20;

fn fp_op_from_code(code: u64) -> FpOp {
    match code {
        0 => FpOp::Add,
        1 => FpOp::Sub,
        2 => FpOp::Mul,
        3 => FpOp::Div,
        4 => FpOp::Nmul,
        5 => FpOp::Max,
        6 => FpOp::Min,
        7 => FpOp::MaxNm,
        8 => FpOp::MinNm,
        9 => FpOp::Sqrt,
        10 => FpOp::Abs,
        11 => FpOp::Neg,
        12 => FpOp::RoundA,
        13 => FpOp::RoundZ,
        14 => FpOp::RoundM,
        15 => FpOp::RoundP,
        16 => FpOp::RoundN,
        17 => FpOp::RoundI,
        _ => FpOp::Add,
    }
}

fn fp_round_from_code(code: u64) -> FpRound {
    match code {
        0 => FpRound::NearestEven,
        1 => FpRound::Away,
        2 => FpRound::PlusInf,
        3 => FpRound::MinusInf,
        _ => FpRound::Zero,
    }
}

fn vec_op_from_code(code: u64) -> VecOp {
    match code {
        0 => VecOp::Add,
        1 => VecOp::Sub,
        2 => VecOp::And,
        3 => VecOp::Orr,
        4 => VecOp::Eor,
        5 => VecOp::FAdd,
        6 => VecOp::FSub,
        7 => VecOp::FMul,
        8 => VecOp::FDiv,
        9 => VecOp::FMax,
        10 => VecOp::FMin,
        11 => VecOp::FMaxNm,
        12 => VecOp::FMinNm,
        13 => VecOp::Mul,
        14 => VecOp::Mla,
        15 => VecOp::Mls,
        16 => VecOp::Fmla,
        _ => VecOp::Fmls,
    }
}

fn atomic_op_from_code(code: u64) -> AtomicOp {
    match code {
        0 => AtomicOp::Add,
        1 => AtomicOp::Clr,
        2 => AtomicOp::Eor,
        3 => AtomicOp::Set,
        4 => AtomicOp::SMax,
        5 => AtomicOp::SMin,
        6 => AtomicOp::UMax,
        7 => AtomicOp::UMin,
        _ => AtomicOp::Swap,
    }
}

pub(super) extern "C" fn arm_helper_fp(
    ctx_ptr: u64,
    tag: u64,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
) -> u64 {
    // SAFETY: helper calls pass the live HelperContext pointer, whose cpu_ptr
    // points at the ArmCpu currently executing the translated block.
    let ctx = unsafe { &mut *(ctx_ptr as *mut HelperContext) };
    let cpu_ptr = ctx.cpu_ptr;
    // SAFETY: same lifetime contract as helper_load/helper_store; FP/SIMD
    // state lives in the ArmCpu and is not aliased by ArmJitState.
    let cpu = unsafe { &mut *(cpu_ptr as *mut ArmCpu) };
    match tag {
        FP_HELPER_FP3 => {
            let op = fp_op_from_code(a & 0xFF);
            let dp = (a >> 8) & 1 != 0;
            let rd = ((a >> 9) & 0x1F) as u8;
            let rn = ((a >> 14) & 0x1F) as u8;
            let rm = ((a >> 19) & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let y = fp_read(&cpu.arch.fp_simd, rm, dp);
            let result = fp_binary(op, dp, x, y);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_FP_FMA => {
            let dp = a & 1 != 0;
            let negate = (a >> 1) & 1 != 0;
            let subtract = (a >> 2) & 1 != 0;
            let rd = ((a >> 3) & 0x1F) as u8;
            let rn = ((a >> 8) & 0x1F) as u8;
            let rm = ((a >> 13) & 0x1F) as u8;
            let ra = (b & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let y = fp_read(&cpu.arch.fp_simd, rm, dp);
            let z = fp_read(&cpu.arch.fp_simd, ra, dp);
            let result = fp_fma(dp, x, y, z, negate, subtract);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_FP1 => {
            let op = fp_op_from_code(a & 0xFF);
            let dp = (a >> 8) & 1 != 0;
            let rd = ((a >> 9) & 0x1F) as u8;
            let rn = ((a >> 14) & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let result = fp_unary(op, dp, x, cpu.arch.fp_simd.fpcr);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_MOV_REG => {
            let dp = a & 1 != 0;
            let rd = ((a >> 1) & 0x1F) as u8;
            let rn = ((a >> 6) & 0x1F) as u8;
            let value = fp_read(&cpu.arch.fp_simd, rn, dp);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, value);
            0
        }
        FP_HELPER_MOV_IMM => {
            let imm8 = (a & 0xFF) as u8;
            let dp = (a >> 8) & 1 != 0;
            let rd = ((a >> 9) & 0x1F) as u8;
            let value = fp_expand_imm(imm8, dp);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, value);
            0
        }
        FP_HELPER_CVT_PRECISION => {
            let to_double = a & 1 != 0;
            let rd = ((a >> 1) & 0x1F) as u8;
            let rn = ((a >> 6) & 0x1F) as u8;
            let source = fp_read(&cpu.arch.fp_simd, rn, !to_double);
            let value = fp_cvt_precision(to_double, source);
            fp_write(&mut cpu.arch.fp_simd, rd, to_double, value);
            0
        }
        FP_HELPER_MOV_GPR => {
            let dp = a & 1 != 0;
            let to_fp = (a >> 1) & 1 != 0;
            let fp = ((a >> 2) & 0x1F) as u8;
            if to_fp {
                let value = if dp { b } else { b & 0xFFFF_FFFF };
                fp_write(&mut cpu.arch.fp_simd, fp, dp, value);
                0
            } else {
                let value = fp_read(&cpu.arch.fp_simd, fp, dp);
                if dp {
                    value
                } else {
                    value & 0xFFFF_FFFF
                }
            }
        }
        FP_HELPER_CVT_INT => {
            let dp = a & 1 != 0;
            let sf = (a >> 1) & 1 != 0;
            let unsigned = (a >> 2) & 1 != 0;
            let round = fp_round_from_code((a >> 3) & 7);
            let rn = ((a >> 8) & 0x1F) as u8;
            let source = fp_read(&cpu.arch.fp_simd, rn, dp);
            let result = fp_cvt_int(dp, source, sf, unsigned, round);
            if sf {
                result
            } else {
                result & 0xFFFF_FFFF
            }
        }
        FP_HELPER_CVT_FP => {
            let dp = a & 1 != 0;
            let sf = (a >> 1) & 1 != 0;
            let unsigned = (a >> 2) & 1 != 0;
            let rd = ((a >> 8) & 0x1F) as u8;
            let result = fp_cvt_from_int(dp, b, sf, unsigned);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_COMPARE => {
            let dp = a & 1 != 0;
            let to_zero = (a >> 1) & 1 != 0;
            let rn = ((a >> 2) & 0x1F) as u8;
            let rm = ((a >> 7) & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let y = if to_zero {
                0
            } else {
                fp_read(&cpu.arch.fp_simd, rm, dp)
            };
            u64::from(fp_compare(dp, x, y))
        }
        FP_HELPER_CSEL => {
            let dp = a & 1 != 0;
            let rd = ((a >> 1) & 0x1F) as u8;
            let rn = ((a >> 6) & 0x1F) as u8;
            let rm = ((a >> 11) & 0x1F) as u8;
            let value = if b & 1 != 0 {
                fp_read(&cpu.arch.fp_simd, rn, dp)
            } else {
                fp_read(&cpu.arch.fp_simd, rm, dp)
            };
            fp_write(&mut cpu.arch.fp_simd, rd, dp, value);
            0
        }
        FP_HELPER_VEC_BIN => {
            let op = vec_op_from_code(a & 0xFF);
            let size = ((a >> 8) & 3) as u8;
            let q = (a >> 16) & 1 != 0;
            let rd = ((a >> 17) & 0x1F) as u8;
            let rn = ((a >> 22) & 0x1F) as u8;
            let rm = ((a >> 27) & 0x1F) as u8;
            let accum = vec_bits(&cpu.arch.fp_simd, rd);
            let av = vec_bits(&cpu.arch.fp_simd, rn);
            let bv = vec_bits(&cpu.arch.fp_simd, rm);
            let result = vec_bin(op, size, q, accum, av, bv);
            set_vec_bits(&mut cpu.arch.fp_simd, rd, result);
            0
        }
        FP_HELPER_VEC_MOVI => {
            let imm8 = (a & 0xFF) as u8;
            let cmode = ((a >> 8) & 0xF) as u8;
            let op = (a >> 12) & 1 != 0;
            let q = (a >> 13) & 1 != 0;
            let rd = ((a >> 14) & 0x1F) as u8;
            if let Some((bits, _)) = vec_movi(q, imm8, cmode, op) {
                set_vec_bits(&mut cpu.arch.fp_simd, rd, bits);
            }
            0
        }
        FP_HELPER_DUP_ELEMENT => {
            let q = a & 1 != 0;
            let size = ((a >> 1) & 3) as u8;
            let lane = ((a >> 3) & 0xF) as u8;
            let rd = ((a >> 7) & 0x1F) as u8;
            let rn = ((a >> 12) & 0x1F) as u8;
            let bits = dup_element(&cpu.arch.fp_simd, q, rn, size, lane);
            set_vec_bits(&mut cpu.arch.fp_simd, rd, bits);
            0
        }
        FP_HELPER_DUP_GENERAL => {
            let q = a & 1 != 0;
            let size = ((a >> 1) & 3) as u8;
            let rd = ((a >> 3) & 0x1F) as u8;
            let value = if size == 3 { b } else { b & 0xFFFF_FFFF };
            let bits = dup_general(q, value, size);
            set_vec_bits(&mut cpu.arch.fp_simd, rd, bits);
            0
        }
        FP_HELPER_SET_REG => {
            let reg = (a & 0x1F) as usize;
            cpu.arch.fp_simd.v[reg] = [b, c];
            0
        }
        FP_HELPER_GET_REG => {
            let reg = (a & 0x1F) as usize;
            let word = (b & 1) as usize;
            cpu.arch.fp_simd.v[reg][word]
        }
        FP_HELPER_ATOMIC => {
            ctx.fault = 0;
            let size = (a & 0xFF) as u8;
            let op = atomic_op_from_code((a >> 8) & 0xFF);
            let _guard = lse_lock().lock().unwrap_or_else(|err| err.into_inner());
            let old = match cpu.mem_read_checked(b, usize::from(size), AccessType::Load, b) {
                Ok(value) => value & size_mask(size),
                Err(fault) => {
                    cpu.jit_fault = Some(fault);
                    ctx.fault = 1;
                    return 0;
                }
            };
            let new = apply_atomic(op, old, c, size);
            if let Err(fault) =
                cpu.mem_write_checked(b, usize::from(size), new, AccessType::Store, b)
            {
                cpu.jit_fault = Some(fault);
                ctx.fault = 1;
                return old;
            }
            old
        }
        FP_HELPER_CAS => {
            ctx.fault = 0;
            let size = (a & 0xFF) as u8;
            let _guard = lse_lock().lock().unwrap_or_else(|err| err.into_inner());
            let old = match cpu.mem_read_checked(b, usize::from(size), AccessType::Load, b) {
                Ok(value) => value & size_mask(size),
                Err(fault) => {
                    cpu.jit_fault = Some(fault);
                    ctx.fault = 1;
                    return 0;
                }
            };
            if old == (c & size_mask(size)) {
                if let Err(fault) = cpu.mem_write_checked(
                    b,
                    usize::from(size),
                    d & size_mask(size),
                    AccessType::Store,
                    b,
                ) {
                    cpu.jit_fault = Some(fault);
                    ctx.fault = 1;
                }
            }
            old
        }
        FP_HELPER_DC_ZVA => {
            ctx.fault = 0;
            if a & 63 != 0 {
                cpu.jit_fault = Some(AccessFault::alignment(AccessType::Store, a));
                ctx.fault = 1;
                return 0;
            }
            let base = a;
            for offset in (0..64u64).step_by(8) {
                if let Err(fault) =
                    cpu.mem_write_checked(base + offset, 8, 0, AccessType::Store, base + offset)
                {
                    cpu.jit_fault = Some(fault);
                    ctx.fault = 1;
                    return 0;
                }
            }
            0
        }
        _ => 0,
    }
}
