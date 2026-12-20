//! Integer and data-processing instruction lowering.

use super::*;

pub(super) fn emit_integer(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn: Instruction,
    _insn_pc: u64,
) -> Option<bool> {
    match insn {
        Instruction::MovZ { sf, rd, imm, hw } => {
            let value = (imm as u64) << (hw as u64 * 16);
            let raw = iconst(builder, value);
            let value = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::MovK { sf, rd, imm, hw } => {
            let old = load_gpr(builder, ctx.state_ptr, rd);
            let mask = !(0xFFFFu64 << (hw as u64 * 16));
            let old = builder.ins().band_imm_s(old, mask as i64);
            let value = builder
                .ins()
                .bor_imm_s(old, ((imm as u64) << (hw as u64 * 16)) as i64);
            let value = trunc(builder, value, sf);
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::MovN { sf, rd, imm, hw } => {
            let value = !((imm as u64) << (hw as u64 * 16));
            let raw = iconst(builder, value);
            let value = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::AddImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr_or_sp(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr_or_sp(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AddsImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            emit_add_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubsImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            emit_sub_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AddReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AddsReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            emit_add_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubsReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            emit_sub_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AndReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().band(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::OrrReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().bor(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::EorReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().bxor(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AndImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().band_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::OrrImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().bor_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::EorImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().bxor_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AndsImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().band_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            emit_logic_flags(builder, ctx, result, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Madd { sf, rd, rn, rm, ra } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let b = load_gpr(builder, ctx.state_ptr, rm);
            let c = load_gpr(builder, ctx.state_ptr, ra);
            let product = builder.ins().imul(a, b);
            let __raw = builder.ins().iadd(c, product);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Msub { sf, rd, rn, rm, ra } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let b = load_gpr(builder, ctx.state_ptr, rm);
            let c = load_gpr(builder, ctx.state_ptr, ra);
            let product = builder.ins().imul(a, b);
            let __raw = builder.ins().isub(c, product);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Sdiv { sf, rd, rn, rm } => {
            let mut a = load_gpr(builder, ctx.state_ptr, rn);
            let mut b = load_gpr(builder, ctx.state_ptr, rm);
            if !sf {
                a = sign_extend_for_asr(builder, a, false);
                b = sign_extend_for_asr(builder, b, false);
            }
            let call = builder.ins().call(ctx.sdiv_ref, &[a, b]);
            let raw = builder.inst_results(call)[0];
            let result = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Udiv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let b = load_gpr(builder, ctx.state_ptr, rm);
            let a = trunc(builder, a, sf);
            let b = trunc(builder, b, sf);
            let call = builder.ins().call(ctx.udiv_ref, &[a, b]);
            let raw = builder.inst_results(call)[0];
            let result = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Lslv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let a = trunc(builder, a, sf);
            let raw_shift = load_gpr(builder, ctx.state_ptr, rm);
            let shift = builder
                .ins()
                .band_imm_s(raw_shift, if sf { 63 } else { 31 });
            let __raw = builder.ins().ishl(a, shift);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Lsrv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let a = trunc(builder, a, sf);
            let raw_shift = load_gpr(builder, ctx.state_ptr, rm);
            let shift = builder
                .ins()
                .band_imm_s(raw_shift, if sf { 63 } else { 31 });
            let __raw = builder.ins().ushr(a, shift);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Asrv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let raw_shift = load_gpr(builder, ctx.state_ptr, rm);
            let shift = builder
                .ins()
                .band_imm_s(raw_shift, if sf { 63 } else { 31 });
            let a = sign_extend_for_asr(builder, a, sf);
            let __raw = builder.ins().sshr(a, shift);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        _ => return None,
    }
    Some(false)
}
