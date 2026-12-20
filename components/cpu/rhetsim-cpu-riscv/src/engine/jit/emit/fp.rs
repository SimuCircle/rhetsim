//! Floating-point conversion, classification and rounding helpers.

use super::*;

pub(crate) fn load_fp_bits(builder: &mut FunctionBuilder, ctx: &EmitCtx, reg: u8) -> Value {
    builder
        .ins()
        .load(I64, memflags(), ctx.fregs_base, (reg as i32) * 8)
}

pub(crate) fn store_fp_bits(builder: &mut FunctionBuilder, ctx: &EmitCtx, reg: u8, val: Value) {
    builder
        .ins()
        .store(memflags(), val, ctx.fregs_base, (reg as i32) * 8);
}

/// Trap as an illegal instruction when `mstatus.FS` is Off, otherwise
/// continue in a fresh block.
pub(crate) fn emit_fp_guard(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn_pc: u64,
    count: usize,
) {
    let fs = builder.ins().load(I64, memflags(), ctx.state_ptr, STATE_FS);
    let zero = builder.ins().iconst(I64, 0);
    let disabled = builder.ins().icmp(IntCC::Equal, fs, zero);
    let trap_block = builder.create_block();
    let cont_block = builder.create_block();
    builder
        .ins()
        .brif(disabled, trap_block, &[], cont_block, &[]);
    builder.switch_to_block(trap_block);
    builder.seal_block(trap_block);
    emit_exit_insn(builder, ctx.state_ptr, insn_pc, EXIT_TRAP, count, 0);
    builder.ins().jump(ctx.exit_block, &[]);
    builder.switch_to_block(cont_block);
    builder.seal_block(cont_block);
}

pub(crate) fn mark_fp_dirty(builder: &mut FunctionBuilder, ctx: &EmitCtx) {
    let one = builder.ins().iconst(I64, 1);
    builder
        .ins()
        .store(memflags(), one, ctx.state_ptr, STATE_FP_DIRTY);
}

pub(crate) fn boxed_single_bits(builder: &mut FunctionBuilder, bits: Value) -> Value {
    let mask = builder.ins().iconst(I64, 0xFFFF_FFFF);
    let upper = builder.ins().ushr_imm_u(bits, 32);
    let boxed = builder.ins().icmp(IntCC::Equal, upper, mask);
    let low = builder.ins().band(bits, mask);
    let canonical = builder
        .ins()
        .iconst(I64, crate::isa::fp_math::CANONICAL_F32 as i64);
    builder.ins().select(boxed, low, canonical)
}

pub(crate) fn f32_of(builder: &mut FunctionBuilder, bits: Value) -> Value {
    let eff = boxed_single_bits(builder, bits);
    let low = builder.ins().ireduce(I32, eff);
    builder.ins().bitcast(F32, memflags(), low)
}

pub(crate) fn f64_of(builder: &mut FunctionBuilder, bits: Value) -> Value {
    builder.ins().bitcast(F64, memflags(), bits)
}

pub(crate) fn bits_of_f32(builder: &mut FunctionBuilder, val: Value) -> Value {
    let bits = builder.ins().bitcast(I32, memflags(), val);
    let bits = builder.ins().uextend(I64, bits);
    box_f32(builder, bits)
}

pub(crate) fn bits_of_f64(builder: &mut FunctionBuilder, val: Value) -> Value {
    builder.ins().bitcast(I64, memflags(), val)
}

pub(crate) fn const_f32(builder: &mut FunctionBuilder, bits: u32) -> Value {
    builder.ins().f32const(Ieee32::with_bits(bits))
}

pub(crate) fn const_f64(builder: &mut FunctionBuilder, bits: u64) -> Value {
    builder.ins().f64const(Ieee64::with_bits(bits))
}

pub(crate) fn box_f32(builder: &mut FunctionBuilder, bits: Value) -> Value {
    let mask = builder.ins().iconst(I64, 0xFFFF_FFFF);
    let low = builder.ins().band(bits, mask);
    let upper = builder.ins().iconst(I64, 0xFFFF_FFFF_0000_0000u64 as i64);
    builder.ins().bor(low, upper)
}

/// OR `mask` into `fcsr` when `cond` is true.
pub(crate) fn or_fcsr_if(builder: &mut FunctionBuilder, ctx: &EmitCtx, cond: Value, mask: Value) {
    let zero = builder.ins().iconst(I64, 0);
    let selected = builder.ins().select(cond, mask, zero);
    let fcsr = builder
        .ins()
        .load(I64, memflags(), ctx.state_ptr, STATE_FCSR);
    let updated = builder.ins().bor(fcsr, selected);
    builder
        .ins()
        .store(memflags(), updated, ctx.state_ptr, STATE_FCSR);
}

/// RISC-V minimum/maximum: return the non-NaN operand, canonical NaN when
/// both are NaN, and the sign-mandated zero when both are zero.
pub(crate) fn emit_fp_minmax(
    builder: &mut FunctionBuilder,
    a: Value,
    b: Value,
    is_double: bool,
    take_max: bool,
) -> Value {
    let nan = if is_double {
        const_f64(builder, 0x7FF8_0000_0000_0000)
    } else {
        const_f32(builder, 0x7FC0_0000)
    };
    let zero = if is_double {
        let bits = if take_max { 0 } else { 1u64 << 63 };
        const_f64(builder, bits)
    } else {
        let bits = if take_max { 0 } else { 1u32 << 31 };
        const_f32(builder, bits)
    };
    let a_nan = builder.ins().fcmp(FloatCC::Unordered, a, a);
    let b_nan = builder.ins().fcmp(FloatCC::Unordered, b, b);
    let both_nan = builder.ins().band(a_nan, b_nan);
    let a_zero = builder.ins().fcmp(FloatCC::Equal, a, zero);
    let b_zero = builder.ins().fcmp(FloatCC::Equal, b, zero);
    let both_zero = builder.ins().band(a_zero, b_zero);
    let base = if take_max {
        builder.ins().fmax(a, b)
    } else {
        builder.ins().fmin(a, b)
    };
    let base = builder.ins().select(both_zero, zero, base);
    let only_a_nan = builder.ins().select(a_nan, b, base);
    let either_nan = builder.ins().select(b_nan, a, only_a_nan);
    builder.ins().select(both_nan, nan, either_nan)
}

pub(crate) fn emit_fp_class(builder: &mut FunctionBuilder, bits: Value, is_double: bool) -> Value {
    let (sign_shift, exp_shift, exp_mask, frac_mask, qnan_bit) = if is_double {
        (63u64, 52u64, 0x7FFu64, 0x000F_FFFF_FFFF_FFFFu64, 1u64 << 51)
    } else {
        (31, 23, 0xFF, 0x007F_FFFF, 1u64 << 22)
    };
    let bits = if is_double {
        bits
    } else {
        let mask = builder.ins().iconst(I64, 0xFFFF_FFFF);
        builder.ins().band(bits, mask)
    };
    let sign_shift_v = builder.ins().iconst(I64, sign_shift as i64);
    let sign = builder.ins().ushr(bits, sign_shift_v);
    let one = builder.ins().iconst(I64, 1);
    let sign = builder.ins().band(sign, one);
    let exp_shift_v = builder.ins().iconst(I64, exp_shift as i64);
    let exp = builder.ins().ushr(bits, exp_shift_v);
    let exp_mask_v = builder.ins().iconst(I64, exp_mask as i64);
    let exp = builder.ins().band(exp, exp_mask_v);
    let frac_mask_v = builder.ins().iconst(I64, frac_mask as i64);
    let frac = builder.ins().band(bits, frac_mask_v);
    let zero = builder.ins().iconst(I64, 0);

    let exp_all = builder.ins().icmp(IntCC::Equal, exp, exp_mask_v);
    let exp_zero = builder.ins().icmp(IntCC::Equal, exp, zero);
    let frac_zero = builder.ins().icmp(IntCC::Equal, frac, zero);
    let frac_nonzero = builder.ins().icmp(IntCC::NotEqual, frac, zero);
    let is_neg = builder.ins().icmp(IntCC::NotEqual, sign, zero);

    let is_nan = builder.ins().band(exp_all, frac_nonzero);
    let is_inf = builder.ins().band(exp_all, frac_zero);
    let is_zero = builder.ins().band(exp_zero, frac_zero);
    let is_subnormal = builder.ins().band(exp_zero, frac_nonzero);
    let qnan_bit_v = builder.ins().iconst(I64, qnan_bit as i64);
    let quiet = builder.ins().band(frac, qnan_bit_v);
    let is_quiet = builder.ins().icmp(IntCC::NotEqual, quiet, zero);
    let is_quiet = builder.ins().band(is_nan, is_quiet);

    let val_norm = if_true_else(builder, is_neg, 1 << 1, 1 << 6);
    let val_sub = if_true_else(builder, is_neg, 1 << 2, 1 << 5);
    let val_zero = if_true_else(builder, is_neg, 1 << 3, 1 << 4);
    let val_inf = if_true_else(builder, is_neg, 1 << 0, 1 << 7);
    let val_nan = if_true_else(builder, is_quiet, 1 << 9, 1 << 8);

    let mut result = builder.ins().select(is_subnormal, val_sub, val_norm);
    result = builder.ins().select(is_zero, val_zero, result);
    result = builder.ins().select(is_inf, val_inf, result);
    builder.ins().select(is_nan, val_nan, result)
}

pub(crate) fn if_true_else(builder: &mut FunctionBuilder, cond: Value, yes: u64, no: u64) -> Value {
    let yes_v = builder.ins().iconst(I64, yes as i64);
    let no_v = builder.ins().iconst(I64, no as i64);
    builder.ins().select(cond, yes_v, no_v)
}

pub(crate) fn emit_fp_begin(builder: &mut FunctionBuilder, ctx: &EmitCtx, rm: u8) {
    let rm_v = builder.ins().iconst(I64, rm as i64);
    let _ = builder.ins().call(ctx.fp_begin_ref, &[ctx.state_ptr, rm_v]);
}

pub(crate) fn emit_fp_end(builder: &mut FunctionBuilder, ctx: &EmitCtx) {
    let _ = builder.ins().call(ctx.fp_end_ref, &[ctx.state_ptr]);
}

pub(crate) fn canonicalize_f32(builder: &mut FunctionBuilder, value: Value) -> Value {
    let nan = builder.ins().fcmp(FloatCC::Unordered, value, value);
    let canonical = const_f32(builder, crate::isa::fp_math::CANONICAL_F32);
    builder.ins().select(nan, canonical, value)
}

pub(crate) fn canonicalize_f64(builder: &mut FunctionBuilder, value: Value) -> Value {
    let nan = builder.ins().fcmp(FloatCC::Unordered, value, value);
    let canonical = const_f64(builder, crate::isa::fp_math::CANONICAL_F64);
    builder.ins().select(nan, canonical, value)
}

pub(crate) fn emit_is_nan(builder: &mut FunctionBuilder, bits: Value, is_double: bool) -> Value {
    let (exp_mask, frac_mask) = if is_double {
        (0x7FF0_0000_0000_0000u64, 0x000F_FFFF_FFFF_FFFFu64)
    } else {
        (0x7F80_0000u64, 0x007F_FFFFu64)
    };
    let exp_mask_v = builder.ins().iconst(I64, exp_mask as i64);
    let frac_mask_v = builder.ins().iconst(I64, frac_mask as i64);
    let exp = builder.ins().band(bits, exp_mask_v);
    let frac = builder.ins().band(bits, frac_mask_v);
    let zero = builder.ins().iconst(I64, 0);
    let exp_all = builder.ins().icmp(IntCC::Equal, exp, exp_mask_v);
    let frac_set = builder.ins().icmp(IntCC::NotEqual, frac, zero);
    builder.ins().band(exp_all, frac_set)
}

pub(crate) fn emit_is_snan(builder: &mut FunctionBuilder, bits: Value, is_double: bool) -> Value {
    let quiet_bit = if is_double { 1u64 << 51 } else { 1u64 << 22 };
    let nan = emit_is_nan(builder, bits, is_double);
    let quiet_mask = builder.ins().iconst(I64, quiet_bit as i64);
    let quiet = builder.ins().band(bits, quiet_mask);
    let zero = builder.ins().iconst(I64, 0);
    let not_quiet = builder.ins().icmp(IntCC::Equal, quiet, zero);
    builder.ins().band(nan, not_quiet)
}

pub(crate) fn emit_fcvt_to_int(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    value_bits: Value,
    kind: u8,
    rm: u8,
) -> Value {
    let kind_v = builder.ins().iconst(I64, kind as i64);
    let rm_v = builder.ins().iconst(I64, rm as i64);
    let call = builder.ins().call(
        ctx.fcvt_to_int_ref,
        &[ctx.state_ptr, value_bits, kind_v, rm_v],
    );
    builder.inst_results(call)[0]
}

pub(crate) fn emit_fcvt_from_int(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    value: Value,
    kind: u8,
    is_double: bool,
    rm: u8,
) -> Value {
    let kind_v = builder.ins().iconst(I64, kind as i64);
    let double_v = builder.ins().iconst(I64, is_double as i64);
    let rm_v = builder.ins().iconst(I64, rm as i64);
    let call = builder.ins().call(
        ctx.fcvt_from_int_ref,
        &[ctx.state_ptr, value, kind_v, double_v, rm_v],
    );
    builder.inst_results(call)[0]
}

pub(crate) fn emit_fcvt_fmt(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    bits: Value,
    from_double: bool,
    to_double: bool,
    rm: u8,
) -> Value {
    let from_v = builder.ins().iconst(I64, from_double as i64);
    let to_v = builder.ins().iconst(I64, to_double as i64);
    let rm_v = builder.ins().iconst(I64, rm as i64);
    let call = builder
        .ins()
        .call(ctx.fcvt_fmt_ref, &[ctx.state_ptr, bits, from_v, to_v, rm_v]);
    builder.inst_results(call)[0]
}
