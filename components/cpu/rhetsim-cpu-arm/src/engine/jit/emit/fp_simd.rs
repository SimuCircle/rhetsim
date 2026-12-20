//! Scalar floating-point and SIMD instruction lowering.

use super::*;

pub(super) fn emit_fp_simd(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn: Instruction,
    _insn_pc: u64,
) -> Option<bool> {
    match insn {
        Instruction::Fp3 { op, dp, rd, rn, rm } => {
            let packed = (op as u64)
                | (u64::from(dp) << 8)
                | (u64::from(rd) << 9)
                | (u64::from(rn) << 14)
                | (u64::from(rm) << 19);
            call_fp_const(builder, ctx, FP_HELPER_FP3, packed, 0, 0, 0);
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
            let packed = u64::from(dp)
                | (u64::from(negate) << 1)
                | (u64::from(subtract) << 2)
                | (u64::from(rd) << 3)
                | (u64::from(rn) << 8)
                | (u64::from(rm) << 13);
            let packed = iconst(builder, packed);
            let ra_val = iconst(builder, u64::from(ra));
            let zero = iconst(builder, 0);
            call_fp_helper(builder, ctx, FP_HELPER_FP_FMA, packed, ra_val, zero, zero);
        }
        Instruction::Fp1 { op, dp, rd, rn } => {
            let packed =
                (op as u64) | (u64::from(dp) << 8) | (u64::from(rd) << 9) | (u64::from(rn) << 14);
            call_fp_const(builder, ctx, FP_HELPER_FP1, packed, 0, 0, 0);
        }
        Instruction::FpMovReg { dp, rd, rn } => {
            let packed = u64::from(dp) | (u64::from(rd) << 1) | (u64::from(rn) << 6);
            call_fp_const(builder, ctx, FP_HELPER_MOV_REG, packed, 0, 0, 0);
        }
        Instruction::FpMovImm { dp, rd, imm8 } => {
            let packed = u64::from(imm8) | (u64::from(dp) << 8) | (u64::from(rd) << 9);
            call_fp_const(builder, ctx, FP_HELPER_MOV_IMM, packed, 0, 0, 0);
        }
        Instruction::FpCvtPrecision { to_double, rd, rn } => {
            let packed = u64::from(to_double) | (u64::from(rd) << 1) | (u64::from(rn) << 6);
            call_fp_const(builder, ctx, FP_HELPER_CVT_PRECISION, packed, 0, 0, 0);
        }
        Instruction::FpMovGpr { dp, to_fp, gpr, fp } => {
            let packed = u64::from(dp) | (u64::from(to_fp) << 1) | (u64::from(fp) << 2);
            let packed_val = iconst(builder, packed);
            if to_fp {
                let value = load_gpr(builder, ctx.state_ptr, gpr);
                let zero = iconst(builder, 0);
                call_fp_helper(
                    builder,
                    ctx,
                    FP_HELPER_MOV_GPR,
                    packed_val,
                    value,
                    zero,
                    zero,
                );
            } else {
                let zero = iconst(builder, 0);
                let value = call_fp_helper(
                    builder,
                    ctx,
                    FP_HELPER_MOV_GPR,
                    packed_val,
                    zero,
                    zero,
                    zero,
                );
                store_gpr(builder, ctx.state_ptr, gpr, value);
            }
        }
        Instruction::FpCvtInt {
            dp,
            sf,
            unsigned,
            round,
            rd,
            rn,
        } => {
            let packed = u64::from(dp)
                | (u64::from(sf) << 1)
                | (u64::from(unsigned) << 2)
                | ((round as u64) << 3)
                | (u64::from(rn) << 8);
            let value = call_fp_const(builder, ctx, FP_HELPER_CVT_INT, packed, 0, 0, 0);
            let value = if sf {
                value
            } else {
                builder.ins().band_imm_s(value, 0xFFFF_FFFF)
            };
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::FpCvtFp {
            dp,
            sf,
            unsigned,
            rd,
            rn,
        } => {
            let packed = u64::from(dp)
                | (u64::from(sf) << 1)
                | (u64::from(unsigned) << 2)
                | (u64::from(rd) << 8);
            let value = load_gpr(builder, ctx.state_ptr, rn);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            call_fp_helper(builder, ctx, FP_HELPER_CVT_FP, packed, value, zero, zero);
        }
        Instruction::FpCompare {
            dp,
            rn,
            rm,
            to_zero,
            signal,
        } => {
            let _ = signal;
            let packed = u64::from(dp)
                | (u64::from(to_zero) << 1)
                | (u64::from(rn) << 2)
                | (u64::from(rm) << 7);
            let nzcv = call_fp_const(builder, ctx, FP_HELPER_COMPARE, packed, 0, 0, 0);
            store_state(builder, ctx.state_ptr, STATE_NZCV, nzcv);
        }
        Instruction::FpCsel {
            dp,
            rd,
            rn,
            rm,
            cond,
        } => {
            let packed =
                u64::from(dp) | (u64::from(rd) << 1) | (u64::from(rn) << 6) | (u64::from(rm) << 11);
            let cond_val = cond_value(builder, ctx, cond);
            let cond64 = builder.ins().uextend(I64, cond_val);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            call_fp_helper(builder, ctx, FP_HELPER_CSEL, packed, cond64, zero, zero);
        }
        Instruction::VecBin {
            op,
            size,
            q,
            rd,
            rn,
            rm,
        } => {
            let packed = (op as u64)
                | (u64::from(size) << 8)
                | (u64::from(q) << 16)
                | (u64::from(rd) << 17)
                | (u64::from(rn) << 22)
                | (u64::from(rm) << 27);
            call_fp_const(builder, ctx, FP_HELPER_VEC_BIN, packed, 0, 0, 0);
        }
        Instruction::VecMovi {
            q,
            rd,
            imm8,
            cmode,
            op,
        } => {
            let packed = u64::from(imm8)
                | (u64::from(cmode) << 8)
                | (u64::from(op) << 12)
                | (u64::from(q) << 13)
                | (u64::from(rd) << 14);
            call_fp_const(builder, ctx, FP_HELPER_VEC_MOVI, packed, 0, 0, 0);
        }
        Instruction::VecDupElement {
            q,
            rd,
            rn,
            size,
            lane,
        } => {
            let packed = u64::from(q)
                | (u64::from(size) << 1)
                | (u64::from(lane) << 3)
                | (u64::from(rd) << 7)
                | (u64::from(rn) << 12);
            call_fp_const(builder, ctx, FP_HELPER_DUP_ELEMENT, packed, 0, 0, 0);
        }
        Instruction::VecDupGeneral { q, rd, rn, size } => {
            let packed = u64::from(q) | (u64::from(size) << 1) | (u64::from(rd) << 3);
            let value = load_gpr(builder, ctx.state_ptr, rn);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            call_fp_helper(
                builder,
                ctx,
                FP_HELPER_DUP_GENERAL,
                packed,
                value,
                zero,
                zero,
            );
        }
        _ => return None,
    }
    Some(false)
}
