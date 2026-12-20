//! Floating-point ALU and fused multiply-add lowering.

use super::*;

pub(crate) fn emit_fp_op(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    op: EmitFpOp,
    site: EmitPoint,
) {
    let EmitPoint { insn_pc, count } = site;
    let EmitFpOp {
        funct7,
        funct3,
        rd,
        rs1,
        rs2,
    } = op;
    emit_fp_guard(builder, ctx, insn_pc, count);
    let is_double = funct7 & 1 != 0;
    let a_bits = load_fp_bits(builder, ctx, rs1);
    let b_bits = load_fp_bits(builder, ctx, rs2);
    let mut fp_result: Option<Value> = None;
    let mut int_result: Option<Value> = None;
    let mut trap = false;

    match funct7 {
        0x00 | 0x01 => {
            let v = if is_double {
                let a = f64_of(builder, a_bits);
                let b = f64_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fadd(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f64(builder, r);
                bits_of_f64(builder, r)
            } else {
                let a = f32_of(builder, a_bits);
                let b = f32_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fadd(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f32(builder, r);
                bits_of_f32(builder, r)
            };
            fp_result = Some(v);
        }
        0x04 | 0x05 => {
            let v = if is_double {
                let a = f64_of(builder, a_bits);
                let b = f64_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fsub(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f64(builder, r);
                bits_of_f64(builder, r)
            } else {
                let a = f32_of(builder, a_bits);
                let b = f32_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fsub(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f32(builder, r);
                bits_of_f32(builder, r)
            };
            fp_result = Some(v);
        }
        0x08 | 0x09 => {
            let v = if is_double {
                let a = f64_of(builder, a_bits);
                let b = f64_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fmul(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f64(builder, r);
                bits_of_f64(builder, r)
            } else {
                let a = f32_of(builder, a_bits);
                let b = f32_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fmul(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f32(builder, r);
                bits_of_f32(builder, r)
            };
            fp_result = Some(v);
        }
        0x0C | 0x0D => {
            let v = if is_double {
                let a = f64_of(builder, a_bits);
                let b = f64_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fdiv(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f64(builder, r);
                bits_of_f64(builder, r)
            } else {
                let a = f32_of(builder, a_bits);
                let b = f32_of(builder, b_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().fdiv(a, b);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f32(builder, r);
                bits_of_f32(builder, r)
            };
            fp_result = Some(v);
        }
        0x2C | 0x2D => {
            let v = if is_double {
                let a = f64_of(builder, a_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().sqrt(a);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f64(builder, r);
                bits_of_f64(builder, r)
            } else {
                let a = f32_of(builder, a_bits);
                emit_fp_begin(builder, ctx, funct3);
                let r = builder.ins().sqrt(a);
                emit_fp_end(builder, ctx);
                let r = canonicalize_f32(builder, r);
                bits_of_f32(builder, r)
            };
            fp_result = Some(v);
        }
        0x10 | 0x11 => {
            let (a, b, sign_mask) = if is_double {
                (a_bits, b_bits, 1u64 << 63)
            } else {
                (
                    boxed_single_bits(builder, a_bits),
                    boxed_single_bits(builder, b_bits),
                    1u64 << 31,
                )
            };
            let sign_mask_v = builder.ins().iconst(I64, sign_mask as i64);
            let sign = match funct3 {
                0 => builder.ins().band(b, sign_mask_v),
                1 => {
                    let not_b = builder.ins().bnot(b);
                    builder.ins().band(not_b, sign_mask_v)
                }
                _ => {
                    let x = builder.ins().bxor(a, b);
                    builder.ins().band(x, sign_mask_v)
                }
            };
            let not_mask = builder.ins().bnot(sign_mask_v);
            let keep = builder.ins().band(a, not_mask);
            let out = builder.ins().bor(keep, sign);
            fp_result = Some(if is_double {
                out
            } else {
                box_f32(builder, out)
            });
        }
        0x14 | 0x15 => {
            let take_max = funct3 != 0;
            let (eff_a, eff_b) = if is_double {
                (a_bits, b_bits)
            } else {
                (
                    boxed_single_bits(builder, a_bits),
                    boxed_single_bits(builder, b_bits),
                )
            };
            let snan_a = emit_is_snan(builder, eff_a, is_double);
            let snan_b = emit_is_snan(builder, eff_b, is_double);
            let s_nan = builder.ins().bor(snan_a, snan_b);
            let nv = builder
                .ins()
                .iconst(I64, crate::isa::fp_math::FFLAG_NV as i64);
            or_fcsr_if(builder, ctx, s_nan, nv);
            let v = if is_double {
                let a = f64_of(builder, a_bits);
                let b = f64_of(builder, b_bits);
                let r = emit_fp_minmax(builder, a, b, true, take_max);
                bits_of_f64(builder, r)
            } else {
                let a = f32_of(builder, a_bits);
                let b = f32_of(builder, b_bits);
                let r = emit_fp_minmax(builder, a, b, false, take_max);
                bits_of_f32(builder, r)
            };
            fp_result = Some(v);
        }
        0x20 => {
            fp_result = Some(emit_fcvt_fmt(builder, ctx, a_bits, true, false, funct3));
        }
        0x21 => {
            fp_result = Some(emit_fcvt_fmt(builder, ctx, a_bits, false, true, funct3));
        }
        0x50 | 0x51 => {
            let (eff_a, eff_b) = if is_double {
                (a_bits, b_bits)
            } else {
                (
                    boxed_single_bits(builder, a_bits),
                    boxed_single_bits(builder, b_bits),
                )
            };
            let invalid = if funct3 == 2 {
                let snan_a = emit_is_snan(builder, eff_a, is_double);
                let snan_b = emit_is_snan(builder, eff_b, is_double);
                builder.ins().bor(snan_a, snan_b)
            } else {
                let nan_a = emit_is_nan(builder, eff_a, is_double);
                let nan_b = emit_is_nan(builder, eff_b, is_double);
                builder.ins().bor(nan_a, nan_b)
            };
            let nv = builder
                .ins()
                .iconst(I64, crate::isa::fp_math::FFLAG_NV as i64);
            or_fcsr_if(builder, ctx, invalid, nv);
            let cc = match funct3 {
                2 => FloatCC::Equal,
                1 => FloatCC::LessThan,
                _ => FloatCC::LessThanOrEqual,
            };
            let cmp = if is_double {
                let a = f64_of(builder, a_bits);
                let b = f64_of(builder, b_bits);
                builder.ins().fcmp(cc, a, b)
            } else {
                let a = f32_of(builder, a_bits);
                let b = f32_of(builder, b_bits);
                builder.ins().fcmp(cc, a, b)
            };
            int_result = Some(builder.ins().uextend(I64, cmp));
        }
        0x60 | 0x61 => {
            let value_bits = if is_double {
                let a = f64_of(builder, a_bits);
                bits_of_f64(builder, a)
            } else {
                let a = f32_of(builder, a_bits);
                let promoted = builder.ins().fpromote(F64, a);
                bits_of_f64(builder, promoted)
            };
            int_result = Some(emit_fcvt_to_int(builder, ctx, value_bits, rs2, funct3));
        }
        0x68 | 0x69 => {
            let x = load_reg(builder, ctx.state_ptr, rs1);
            let bits = emit_fcvt_from_int(builder, ctx, x, rs2, is_double, funct3);
            fp_result = Some(bits);
        }
        0x70 => {
            if funct3 == 1 {
                let bits = boxed_single_bits(builder, a_bits);
                int_result = Some(emit_fp_class(builder, bits, false));
            } else {
                let v = builder.ins().ireduce(I32, a_bits);
                int_result = Some(builder.ins().sextend(I64, v));
            }
        }
        0x71 => {
            if funct3 == 1 {
                int_result = Some(emit_fp_class(builder, a_bits, true));
            } else {
                int_result = Some(a_bits);
            }
        }
        0x78 => {
            let x = load_reg(builder, ctx.state_ptr, rs1);
            let v = builder.ins().ireduce(I32, x);
            let v = builder.ins().uextend(I64, v);
            fp_result = Some(box_f32(builder, v));
        }
        0x79 => {
            let x = load_reg(builder, ctx.state_ptr, rs1);
            fp_result = Some(x);
        }
        _ => trap = true,
    }

    if trap {
        emit_trap(builder, ctx, insn_pc, count);
        return;
    }
    if let Some(v) = int_result {
        store_rd(builder, ctx.state_ptr, rd, v);
    }
    if let Some(v) = fp_result {
        store_fp_bits(builder, ctx, rd, v);
    }
    mark_fp_dirty(builder, ctx);
}

pub(crate) fn emit_fp_fma(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    op: EmitFpFma,
    site: EmitPoint,
) {
    let EmitPoint { insn_pc, count } = site;
    let EmitFpFma {
        opcode,
        funct7,
        rm,
        rd,
        rs1,
        rs2,
        rs3,
    } = op;
    emit_fp_guard(builder, ctx, insn_pc, count);
    let is_double = funct7 & 1 != 0;
    let a_bits = load_fp_bits(builder, ctx, rs1);
    let b_bits = load_fp_bits(builder, ctx, rs2);
    let c_bits = load_fp_bits(builder, ctx, rs3);
    let bits = if is_double {
        let a = f64_of(builder, a_bits);
        let b = f64_of(builder, b_bits);
        let c = f64_of(builder, c_bits);
        let neg_a = builder.ins().fneg(a);
        let neg_c = builder.ins().fneg(c);
        emit_fp_begin(builder, ctx, rm);
        let v = match opcode {
            0x43 => builder.ins().fma(a, b, c),
            0x47 => builder.ins().fma(a, b, neg_c),
            0x4B => builder.ins().fma(neg_a, b, c),
            _ => builder.ins().fma(neg_a, b, neg_c),
        };
        emit_fp_end(builder, ctx);
        let v = canonicalize_f64(builder, v);
        bits_of_f64(builder, v)
    } else {
        let a = f32_of(builder, a_bits);
        let b = f32_of(builder, b_bits);
        let c = f32_of(builder, c_bits);
        let neg_a = builder.ins().fneg(a);
        let neg_c = builder.ins().fneg(c);
        emit_fp_begin(builder, ctx, rm);
        let v = match opcode {
            0x43 => builder.ins().fma(a, b, c),
            0x47 => builder.ins().fma(a, b, neg_c),
            0x4B => builder.ins().fma(neg_a, b, c),
            _ => builder.ins().fma(neg_a, b, neg_c),
        };
        emit_fp_end(builder, ctx);
        let v = canonicalize_f32(builder, v);
        bits_of_f32(builder, v)
    };
    store_fp_bits(builder, ctx, rd, bits);
    mark_fp_dirty(builder, ctx);
}
