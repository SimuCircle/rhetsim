//! Integer M-extension and bitmanip lowering helpers.

use super::*;

pub(crate) fn emit_m_op(
    builder: &mut FunctionBuilder,
    funct3: u8,
    a: cranelift_codegen::ir::Value,
    b: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    match funct3 {
        0 => builder.ins().imul(a, b),
        1 => builder.ins().smulhi(a, b),
        2 => {
            // MULHSU: signed(a) × unsigned(b), high 64
            let umulhi = builder.ins().umulhi(a, b);
            let s63 = builder.ins().iconst(I64, 63);
            let a_sign = builder.ins().sshr(a, s63);
            let correction = builder.ins().imul(a_sign, b);
            builder.ins().iadd(umulhi, correction)
        }
        3 => builder.ins().umulhi(a, b),
        4 => {
            // DIV signed: b==0 → -1, MIN/-1 → MIN. Host idiv faults on both,
            // so substitute a safe divisor and select the architectural result.
            let zero = builder.ins().iconst(I64, 0);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, zero);
            let neg1 = builder.ins().iconst(I64, -1i64);
            let one = builder.ins().iconst(I64, 1);
            let min = builder.ins().iconst(I64, i64::MIN);
            let a_min = builder.ins().icmp(IntCC::Equal, a, min);
            let b_neg1 = builder.ins().icmp(IntCC::Equal, b, neg1);
            let overflow = builder.ins().band(a_min, b_neg1);
            let safe_b = builder.ins().select(is_zero, one, b);
            let safe_b = builder.ins().select(overflow, one, safe_b);
            let result = builder.ins().sdiv(a, safe_b);
            let result = builder.ins().select(overflow, a, result);
            builder.ins().select(is_zero, neg1, result)
        }
        5 => {
            let zero = builder.ins().iconst(I64, 0);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, zero);
            let neg1 = builder.ins().iconst(I64, -1i64);
            let one = builder.ins().iconst(I64, 1);
            let safe_b = builder.ins().select(is_zero, one, b);
            let result = builder.ins().udiv(a, safe_b);
            builder.ins().select(is_zero, neg1, result)
        }
        6 => {
            // REM signed: b==0 → a, MIN/-1 → 0.
            let zero = builder.ins().iconst(I64, 0);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, zero);
            let neg1 = builder.ins().iconst(I64, -1i64);
            let one = builder.ins().iconst(I64, 1);
            let min = builder.ins().iconst(I64, i64::MIN);
            let a_min = builder.ins().icmp(IntCC::Equal, a, min);
            let b_neg1 = builder.ins().icmp(IntCC::Equal, b, neg1);
            let overflow = builder.ins().band(a_min, b_neg1);
            let safe_b = builder.ins().select(is_zero, one, b);
            let safe_b = builder.ins().select(overflow, one, safe_b);
            let result = builder.ins().srem(a, safe_b);
            let result = builder.ins().select(overflow, zero, result);
            builder.ins().select(is_zero, a, result)
        }
        7 => {
            let zero = builder.ins().iconst(I64, 0);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, zero);
            let one = builder.ins().iconst(I64, 1);
            let safe_b = builder.ins().select(is_zero, one, b);
            let result = builder.ins().urem(a, safe_b);
            builder.ins().select(is_zero, a, result)
        }
        _ => a,
    }
}

pub(crate) fn call_clmul(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    which: usize,
    a: Value,
    b: Value,
) -> Value {
    let call = builder.ins().call(ctx.clmul_refs[which], &[a, b]);
    builder.inst_results(call)[0]
}

pub(crate) fn orc_b(builder: &mut FunctionBuilder, a: Value) -> Value {
    let mask = builder.ins().iconst(I64, 0x7F7F_7F7F_7F7F_7F7F);
    let high = builder.ins().iconst(I64, 0x8080_8080_8080_8080u64 as i64);
    let seven = builder.ins().iconst(I64, 7);
    let mult = builder.ins().iconst(I64, 0xFF);
    let low = builder.ins().band(a, mask);
    let sum = builder.ins().iadd(low, mask);
    let t = builder.ins().bor(sum, a);
    let bit7 = builder.ins().band(t, high);
    let ones = builder.ins().ushr(bit7, seven);
    builder.ins().imul(ones, mult)
}

pub(crate) fn emit_bitmanip(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    op: EmitBitmanip,
    site: EmitPoint,
) {
    let EmitPoint { insn_pc, count } = site;
    let EmitBitmanip {
        opcode,
        funct7,
        funct3,
        rd,
        rs1,
        rs2,
    } = op;
    let a = load_reg(builder, ctx.state_ptr, rs1);
    let b = load_reg(builder, ctx.state_ptr, rs2);
    let shift_mask = builder.ins().iconst(I64, 0x3F);
    let one = builder.ins().iconst(I64, 1);
    let val = match (opcode, funct7, funct3) {
        (0x33, 0x10, 2) => {
            let sh = builder.ins().ishl(a, one);
            Some(builder.ins().iadd(sh, b))
        }
        (0x33, 0x10, 4) => {
            let amt = builder.ins().iconst(I64, 2);
            let sh = builder.ins().ishl(a, amt);
            Some(builder.ins().iadd(sh, b))
        }
        (0x33, 0x10, 6) => {
            let amt = builder.ins().iconst(I64, 3);
            let sh = builder.ins().ishl(a, amt);
            Some(builder.ins().iadd(sh, b))
        }
        (0x33, 0x20, 4) => {
            let x = builder.ins().bxor(a, b);
            Some(builder.ins().bnot(x))
        }
        (0x33, 0x20, 6) => {
            let not_b = builder.ins().bnot(b);
            Some(builder.ins().bor(a, not_b))
        }
        (0x33, 0x20, 7) => {
            let not_b = builder.ins().bnot(b);
            Some(builder.ins().band(a, not_b))
        }
        (0x33, 0x05, 1) => Some(call_clmul(builder, ctx, 0, a, b)),
        (0x33, 0x05, 2) => Some(call_clmul(builder, ctx, 2, a, b)),
        (0x33, 0x05, 3) => Some(call_clmul(builder, ctx, 1, a, b)),
        (0x33, 0x05, 4) => Some(builder.ins().smin(a, b)),
        (0x33, 0x05, 5) => Some(builder.ins().umin(a, b)),
        (0x33, 0x05, 6) => Some(builder.ins().smax(a, b)),
        (0x33, 0x05, 7) => Some(builder.ins().umax(a, b)),
        (0x33, 0x14, 1) => {
            let sh = builder.ins().band(b, shift_mask);
            let bit = builder.ins().ishl(one, sh);
            Some(builder.ins().bor(a, bit))
        }
        (0x33, 0x24, 1) => {
            let sh = builder.ins().band(b, shift_mask);
            let bit = builder.ins().ishl(one, sh);
            let not_bit = builder.ins().bnot(bit);
            Some(builder.ins().band(a, not_bit))
        }
        (0x33, 0x24, 5) => {
            let sh = builder.ins().band(b, shift_mask);
            let shifted = builder.ins().ushr(a, sh);
            Some(builder.ins().band(shifted, one))
        }
        (0x33, 0x34, 1) => {
            let sh = builder.ins().band(b, shift_mask);
            let bit = builder.ins().ishl(one, sh);
            Some(builder.ins().bxor(a, bit))
        }
        (0x33, 0x30, 1) => {
            let sh = builder.ins().band(b, shift_mask);
            Some(builder.ins().rotl(a, sh))
        }
        (0x33, 0x30, 5) => {
            let sh = builder.ins().band(b, shift_mask);
            Some(builder.ins().rotr(a, sh))
        }
        (0x3B, 0x04, 0) => {
            let az = builder.ins().ireduce(I32, a);
            let az = builder.ins().uextend(I64, az);
            Some(builder.ins().iadd(az, b))
        }
        (0x3B, 0x04, 4) => {
            let mask = builder.ins().iconst(I64, 0xFFFF);
            Some(builder.ins().band(a, mask))
        }
        (0x3B, 0x10, 2) | (0x3B, 0x10, 4) | (0x3B, 0x10, 6) => {
            let shift = match funct3 {
                2 => 1,
                4 => 2,
                _ => 3,
            };
            let az = builder.ins().ireduce(I32, a);
            let az = builder.ins().uextend(I64, az);
            let amt = builder.ins().iconst(I64, shift);
            let sh = builder.ins().ishl(az, amt);
            Some(builder.ins().iadd(sh, b))
        }
        (0x3B, 0x30, 1) | (0x3B, 0x30, 5) => {
            let a32 = builder.ins().ireduce(I32, a);
            let b32 = builder.ins().ireduce(I32, b);
            let mask = builder.ins().iconst(I32, 0x1F);
            let sh = builder.ins().band(b32, mask);
            let v = if funct3 == 1 {
                builder.ins().rotl(a32, sh)
            } else {
                builder.ins().rotr(a32, sh)
            };
            Some(builder.ins().sextend(I64, v))
        }
        _ => None,
    };
    match val {
        Some(v) => store_rd(builder, ctx.state_ptr, rd, v),
        None => emit_trap(builder, ctx, insn_pc, count),
    }
}

pub(crate) fn emit_bitmanip_imm(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    op: EmitBitmanipImm,
    site: EmitPoint,
) {
    let EmitPoint { insn_pc, count } = site;
    let EmitBitmanipImm {
        opcode,
        funct3,
        rd,
        rs1,
        funct12,
    } = op;
    let a = load_reg(builder, ctx.state_ptr, rs1);
    let f = funct12;
    let one = builder.ins().iconst(I64, 1);
    let val = match (opcode, funct3, f) {
        (0x13, 5, 0x6B8) => Some(builder.ins().bswap(a)),
        (0x13, 5, 0x287) => Some(orc_b(builder, a)),
        (0x13, 5, f) if (0x600..0x640).contains(&f) => {
            let sh = builder.ins().iconst(I64, (f & 0x3F) as i64);
            Some(builder.ins().rotr(a, sh))
        }
        (0x13, 5, f) if (0x480..0x4C0).contains(&f) => {
            let sh = builder.ins().iconst(I64, (f & 0x3F) as i64);
            let shifted = builder.ins().ushr(a, sh);
            Some(builder.ins().band(shifted, one))
        }
        (0x1B, 1, 0x600) => {
            let v = builder.ins().ireduce(I32, a);
            let v = builder.ins().clz(v);
            Some(builder.ins().uextend(I64, v))
        }
        (0x1B, 1, 0x601) => {
            let v = builder.ins().ireduce(I32, a);
            let v = builder.ins().ctz(v);
            Some(builder.ins().uextend(I64, v))
        }
        (0x1B, 1, 0x602) => {
            let v = builder.ins().ireduce(I32, a);
            let v = builder.ins().popcnt(v);
            Some(builder.ins().uextend(I64, v))
        }
        (0x1B, 1, f) if f >> 5 == 0x04 || f >> 5 == 0x05 => {
            let az = builder.ins().ireduce(I32, a);
            let az = builder.ins().uextend(I64, az);
            let sh = builder.ins().iconst(I64, (f & 0x3F) as i64);
            Some(builder.ins().ishl(az, sh))
        }
        (0x1B, 5, f) if (0x600..0x640).contains(&f) => {
            let a32 = builder.ins().ireduce(I32, a);
            let sh = builder.ins().iconst(I32, (f & 0x1F) as i64);
            let v = builder.ins().rotr(a32, sh);
            Some(builder.ins().sextend(I64, v))
        }
        (0x13, 1, 0x600) => Some(builder.ins().clz(a)),
        (0x13, 1, 0x601) => Some(builder.ins().ctz(a)),
        (0x13, 1, 0x602) => Some(builder.ins().popcnt(a)),
        (0x13, 1, 0x604) => {
            let v = builder.ins().ireduce(I8, a);
            Some(builder.ins().sextend(I64, v))
        }
        (0x13, 1, 0x605) => {
            let v = builder.ins().ireduce(I16, a);
            Some(builder.ins().sextend(I64, v))
        }
        (0x13, 1, f) if (0x280..0x2C0).contains(&f) => {
            let sh = builder.ins().iconst(I64, (f & 0x3F) as i64);
            let bit = builder.ins().ishl(one, sh);
            Some(builder.ins().bor(a, bit))
        }
        (0x13, 1, f) if (0x480..0x4C0).contains(&f) => {
            let sh = builder.ins().iconst(I64, (f & 0x3F) as i64);
            let bit = builder.ins().ishl(one, sh);
            let not_bit = builder.ins().bnot(bit);
            Some(builder.ins().band(a, not_bit))
        }
        (0x13, 1, f) if (0x680..0x6C0).contains(&f) => {
            let sh = builder.ins().iconst(I64, (f & 0x3F) as i64);
            let bit = builder.ins().ishl(one, sh);
            Some(builder.ins().bxor(a, bit))
        }
        _ => None,
    };
    match val {
        Some(v) => store_rd(builder, ctx.state_ptr, rd, v),
        None => emit_trap(builder, ctx, insn_pc, count),
    }
}

pub(crate) fn emit_m32_op(
    builder: &mut FunctionBuilder,
    funct3: u8,
    a: cranelift_codegen::ir::Value,
    b: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    match funct3 {
        0 => builder.ins().imul(a, b),
        4 => {
            let zero = builder.ins().iconst(I64, 0);
            let z32 = builder.ins().ireduce(I32, zero);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, z32);
            let neg1 = builder.ins().iconst(I64, -1i64);
            let n32 = builder.ins().ireduce(I32, neg1);
            let one = builder.ins().iconst(I64, 1);
            let o32 = builder.ins().ireduce(I32, one);
            let min = builder.ins().iconst(I64, i32::MIN as i64);
            let min32 = builder.ins().ireduce(I32, min);
            let a_min = builder.ins().icmp(IntCC::Equal, a, min32);
            let b_neg1 = builder.ins().icmp(IntCC::Equal, b, n32);
            let overflow = builder.ins().band(a_min, b_neg1);
            let safe_b = builder.ins().select(is_zero, o32, b);
            let safe_b = builder.ins().select(overflow, o32, safe_b);
            let result = builder.ins().sdiv(a, safe_b);
            let result = builder.ins().select(overflow, a, result);
            builder.ins().select(is_zero, n32, result)
        }
        5 => {
            let zero = builder.ins().iconst(I64, 0);
            let z32 = builder.ins().ireduce(I32, zero);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, z32);
            let neg1 = builder.ins().iconst(I64, -1i64);
            let n32 = builder.ins().ireduce(I32, neg1);
            let one = builder.ins().iconst(I64, 1);
            let o32 = builder.ins().ireduce(I32, one);
            let safe_b = builder.ins().select(is_zero, o32, b);
            let result = builder.ins().udiv(a, safe_b);
            builder.ins().select(is_zero, n32, result)
        }
        6 => {
            let zero = builder.ins().iconst(I64, 0);
            let z32 = builder.ins().ireduce(I32, zero);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, z32);
            let neg1 = builder.ins().iconst(I64, -1i64);
            let n32 = builder.ins().ireduce(I32, neg1);
            let one = builder.ins().iconst(I64, 1);
            let o32 = builder.ins().ireduce(I32, one);
            let min = builder.ins().iconst(I64, i32::MIN as i64);
            let min32 = builder.ins().ireduce(I32, min);
            let a_min = builder.ins().icmp(IntCC::Equal, a, min32);
            let b_neg1 = builder.ins().icmp(IntCC::Equal, b, n32);
            let overflow = builder.ins().band(a_min, b_neg1);
            let safe_b = builder.ins().select(is_zero, o32, b);
            let safe_b = builder.ins().select(overflow, o32, safe_b);
            let result = builder.ins().srem(a, safe_b);
            let result = builder.ins().select(overflow, z32, result);
            builder.ins().select(is_zero, a, result)
        }
        7 => {
            let zero = builder.ins().iconst(I64, 0);
            let z32 = builder.ins().ireduce(I32, zero);
            let is_zero = builder.ins().icmp(IntCC::Equal, b, z32);
            let one = builder.ins().iconst(I64, 1);
            let o32 = builder.ins().ireduce(I32, one);
            let safe_b = builder.ins().select(is_zero, o32, b);
            let result = builder.ins().urem(a, safe_b);
            builder.ins().select(is_zero, a, result)
        }
        _ => a,
    }
}
