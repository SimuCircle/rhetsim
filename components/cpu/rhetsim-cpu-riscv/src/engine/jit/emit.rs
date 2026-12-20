//! Cranelift emit helpers for the RISC-V JIT translation core.
//! Extracted from `jit.rs` for size; helpers are private to the frontend
//! module and resolve shared types through `super`.

use super::*;

pub(crate) fn load_reg(
    builder: &mut FunctionBuilder,
    state_ptr: cranelift_codegen::ir::Value,
    reg: u8,
) -> cranelift_codegen::ir::Value {
    if reg == 0 {
        builder.ins().iconst(I64, 0)
    } else {
        builder
            .ins()
            .load(I64, memflags(), state_ptr, (reg as i32) * 8)
    }
}

pub(crate) fn emit_exit_with_pc(
    builder: &mut FunctionBuilder,
    state_ptr: cranelift_codegen::ir::Value,
    pc: u64,
    reason: u64,
    count: usize,
) {
    let pc_val = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), pc_val, state_ptr, 256); // offset 32*8
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder.ins().store(memflags(), exit_val, state_ptr, 264); // offset 33*8
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, state_ptr, 288); // offset 36*8
}

pub(crate) fn emit_exit_insn(
    builder: &mut FunctionBuilder,
    state_ptr: cranelift_codegen::ir::Value,
    pc: u64,
    reason: u64,
    count: usize,
    raw_insn: u32,
) {
    let pc_val = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), pc_val, state_ptr, 256);
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder.ins().store(memflags(), exit_val, state_ptr, 264);
    // exit_pc at offset 34*8=272
    let exit_pc = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), exit_pc, state_ptr, 272);
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, state_ptr, 288);
    if raw_insn != 0 {
        let raw_val = builder.ins().iconst(I64, raw_insn as i64);
        builder.ins().store(memflags(), raw_val, state_ptr, 296); // 37*8
    }
}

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

/// Values shared by the instruction emitters in this module.
#[derive(Clone, Copy)]
pub(crate) struct EmitCtx {
    pub(crate) state_ptr: Value,
    pub(crate) mem_ctx: Value,
    pub(crate) read_tlb_base: Value,
    pub(crate) write_tlb_base: Value,
    pub(crate) fregs_base: Value,
    pub(crate) exit_block: Block,
    pub(crate) load_ref: FuncRef,
    pub(crate) store_ref: FuncRef,
    pub(crate) cbo_zero_ref: FuncRef,
    pub(crate) clmul_refs: [FuncRef; 3],
    pub(crate) fp_begin_ref: FuncRef,
    pub(crate) fp_end_ref: FuncRef,
    pub(crate) fcvt_to_int_ref: FuncRef,
    pub(crate) fcvt_from_int_ref: FuncRef,
    pub(crate) fcvt_fmt_ref: FuncRef,
}

/// Translation-point coordinates carried by instruction emitters.
#[derive(Clone, Copy)]
pub(crate) struct EmitPoint {
    pub(crate) insn_pc: u64,
    pub(crate) count: usize,
}

impl EmitPoint {
    pub(crate) fn new(insn_pc: u64, count: usize) -> Self {
        Self { insn_pc, count }
    }
}

/// Decoded FP ALU fields passed to [`emit_fp_op`].
#[derive(Clone, Copy)]
pub(crate) struct EmitFpOp {
    pub(crate) funct7: u8,
    pub(crate) funct3: u8,
    pub(crate) rd: u8,
    pub(crate) rs1: u8,
    pub(crate) rs2: u8,
}

/// Decoded FP fused multiply-add fields passed to [`emit_fp_fma`].
#[derive(Clone, Copy)]
pub(crate) struct EmitFpFma {
    pub(crate) opcode: u8,
    pub(crate) funct7: u8,
    pub(crate) rm: u8,
    pub(crate) rd: u8,
    pub(crate) rs1: u8,
    pub(crate) rs2: u8,
    pub(crate) rs3: u8,
}

/// Decoded register bitmanip fields passed to [`emit_bitmanip`].
#[derive(Clone, Copy)]
pub(crate) struct EmitBitmanip {
    pub(crate) opcode: u8,
    pub(crate) funct7: u8,
    pub(crate) funct3: u8,
    pub(crate) rd: u8,
    pub(crate) rs1: u8,
    pub(crate) rs2: u8,
}

/// Decoded immediate bitmanip fields passed to [`emit_bitmanip_imm`].
#[derive(Clone, Copy)]
pub(crate) struct EmitBitmanipImm {
    pub(crate) opcode: u8,
    pub(crate) funct3: u8,
    pub(crate) rd: u8,
    pub(crate) rs1: u8,
    pub(crate) funct12: u16,
}

pub(crate) fn store_rd(builder: &mut FunctionBuilder, state_ptr: Value, rd: u8, val: Value) {
    if rd != 0 {
        builder
            .ins()
            .store(memflags(), val, state_ptr, (rd as i32) * 8);
    }
}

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
        .iconst(I64, super::fp_math::CANONICAL_F32 as i64);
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

pub(crate) fn emit_trap(builder: &mut FunctionBuilder, ctx: &EmitCtx, insn_pc: u64, count: usize) {
    emit_exit_insn(builder, ctx.state_ptr, insn_pc, EXIT_TRAP, count, 0);
    builder.ins().jump(ctx.exit_block, &[]);
    let next = builder.create_block();
    builder.switch_to_block(next);
    builder.seal_block(next);
}

/// Emit an integer/fp-width guest load with the fast-TLB shortcut and a
/// helper fallback. Returns the zero-extended raw value.
pub(crate) fn emit_guest_load(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    va: Value,
    size_val: i64,
    insn_pc: u64,
    count: usize,
) -> Value {
    let twelve = builder.ins().iconst(I64, 12);
    let va_page = builder.ins().ushr(va, twelve);
    let tlb_mask = builder.ins().iconst(I64, FAST_TLB_MASK);
    let tlb_idx = builder.ins().band(va_page, tlb_mask);
    let four = builder.ins().iconst(I64, 4);
    let entry_offset = builder.ins().ishl(tlb_idx, four);
    let entry_ptr = builder.ins().iadd(ctx.read_tlb_base, entry_offset);
    let tag = builder.ins().load(I64, memflags(), entry_ptr, 0);
    let hit = builder.ins().icmp(IntCC::Equal, tag, va_page);
    // The fast TLB entry covers one virtual page only. Accesses that cross a
    // 4 KiB boundary must take the segmented slow helper.
    let page_mask = builder.ins().iconst(I64, 0xFFF);
    let page_offset = builder.ins().band(va, page_mask);
    let page_limit = builder.ins().iconst(I64, 0x1000 - size_val);
    let within_page = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, page_offset, page_limit);
    let fast_ok = builder.ins().band(hit, within_page);

    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let merge_block = builder.create_block();
    builder.append_block_param(merge_block, I64);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    builder.seal_block(fast_block);
    let addend = builder.ins().load(I64, memflags(), entry_ptr, 8);
    let host_addr = builder.ins().iadd(addend, va);
    let raw_fast = match size_val {
        2 => {
            let v = builder.ins().load(I16, memflags(), host_addr, 0);
            builder.ins().uextend(I64, v)
        }
        4 => {
            let v = builder.ins().load(I32, memflags(), host_addr, 0);
            builder.ins().uextend(I64, v)
        }
        8 => builder.ins().load(I64, memflags(), host_addr, 0),
        _ => {
            let v = builder.ins().load(I8, memflags(), host_addr, 0);
            builder.ins().uextend(I64, v)
        }
    };
    builder
        .ins()
        .jump(merge_block, &[BlockArg::Value(raw_fast)]);

    builder.switch_to_block(slow_block);
    builder.seal_block(slow_block);
    let size_arg = builder.ins().iconst(I64, size_val);
    let call = builder
        .ins()
        .call(ctx.load_ref, &[ctx.mem_ctx, va, size_arg]);
    let raw_slow = builder.inst_results(call)[0];
    let fault_ptr = builder.ins().iadd_imm_s(ctx.mem_ctx, 40);
    let fault = builder.ins().load(I64, memflags(), fault_ptr, 0);
    let zero = builder.ins().iconst(I64, 0);
    let faulted = builder.ins().icmp(IntCC::NotEqual, fault, zero);
    let fault_block = builder.create_block();
    let ok_block = builder.create_block();
    builder.ins().brif(faulted, fault_block, &[], ok_block, &[]);
    builder.switch_to_block(fault_block);
    builder.seal_block(fault_block);
    emit_exit_insn(builder, ctx.state_ptr, insn_pc, EXIT_FAULT, count, 0);
    builder.ins().jump(ctx.exit_block, &[]);
    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    builder
        .ins()
        .jump(merge_block, &[BlockArg::Value(raw_slow)]);

    builder.switch_to_block(merge_block);
    builder.seal_block(merge_block);
    builder.block_params(merge_block)[0]
}

/// Emit a guest store with the fast-TLB shortcut and a helper fallback.
pub(crate) fn emit_guest_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    va: Value,
    size_val: i64,
    val: Value,
    insn_pc: u64,
    count: usize,
) {
    let twelve = builder.ins().iconst(I64, 12);
    let va_page = builder.ins().ushr(va, twelve);
    let tlb_mask = builder.ins().iconst(I64, FAST_TLB_MASK);
    let tlb_idx = builder.ins().band(va_page, tlb_mask);
    let four = builder.ins().iconst(I64, 4);
    let entry_offset = builder.ins().ishl(tlb_idx, four);
    let entry_ptr = builder.ins().iadd(ctx.write_tlb_base, entry_offset);
    let tag = builder.ins().load(I64, memflags(), entry_ptr, 0);
    let hit = builder.ins().icmp(IntCC::Equal, tag, va_page);
    // A single fast-TLB entry cannot cover an access crossing a page.
    let page_mask = builder.ins().iconst(I64, 0xFFF);
    let page_offset = builder.ins().band(va, page_mask);
    let page_limit = builder.ins().iconst(I64, 0x1000 - size_val);
    let within_page = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, page_offset, page_limit);
    let fast_ok = builder.ins().band(hit, within_page);

    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let cont_block = builder.create_block();
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    builder.seal_block(fast_block);
    let addend = builder.ins().load(I64, memflags(), entry_ptr, 8);
    let host_addr = builder.ins().iadd(addend, va);
    match size_val {
        2 => {
            let v = builder.ins().ireduce(I16, val);
            builder.ins().store(memflags(), v, host_addr, 0);
        }
        4 => {
            let v = builder.ins().ireduce(I32, val);
            builder.ins().store(memflags(), v, host_addr, 0);
        }
        8 => {
            builder.ins().store(memflags(), val, host_addr, 0);
        }
        _ => {
            let v = builder.ins().ireduce(I8, val);
            builder.ins().store(memflags(), v, host_addr, 0);
        }
    };
    builder.ins().jump(cont_block, &[]);

    builder.switch_to_block(slow_block);
    builder.seal_block(slow_block);
    let size_arg = builder.ins().iconst(I64, size_val);
    let _ = builder
        .ins()
        .call(ctx.store_ref, &[ctx.mem_ctx, va, size_arg, val]);
    let fault_ptr = builder.ins().iadd_imm_s(ctx.mem_ctx, 40);
    let fault = builder.ins().load(I64, memflags(), fault_ptr, 0);
    let zero = builder.ins().iconst(I64, 0);
    let faulted = builder.ins().icmp(IntCC::NotEqual, fault, zero);
    let fault_block = builder.create_block();
    builder
        .ins()
        .brif(faulted, fault_block, &[], cont_block, &[]);
    builder.switch_to_block(fault_block);
    builder.seal_block(fault_block);
    emit_exit_insn(builder, ctx.state_ptr, insn_pc, EXIT_FAULT, count, 0);
    builder.ins().jump(ctx.exit_block, &[]);

    builder.switch_to_block(cont_block);
    builder.seal_block(cont_block);
}

pub(crate) fn emit_fp_load(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    width: u8,
    rd: u8,
    rs1: u8,
    offset: i64,
    site: EmitPoint,
) {
    let EmitPoint { insn_pc, count } = site;
    emit_fp_guard(builder, ctx, insn_pc, count);
    let base = load_reg(builder, ctx.state_ptr, rs1);
    let off = builder.ins().iconst(I64, offset);
    let va = builder.ins().iadd(base, off);
    let raw = emit_guest_load(builder, ctx, va, width as i64, insn_pc, count);
    let bits = if width == 4 {
        box_f32(builder, raw)
    } else {
        raw
    };
    store_fp_bits(builder, ctx, rd, bits);
    mark_fp_dirty(builder, ctx);
}

pub(crate) fn emit_fp_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    width: u8,
    rs1: u8,
    rs2: u8,
    offset: i64,
    site: EmitPoint,
) {
    let EmitPoint { insn_pc, count } = site;
    emit_fp_guard(builder, ctx, insn_pc, count);
    let base = load_reg(builder, ctx.state_ptr, rs1);
    let off = builder.ins().iconst(I64, offset);
    let va = builder.ins().iadd(base, off);
    let val = load_fp_bits(builder, ctx, rs2);
    emit_guest_store(builder, ctx, va, width as i64, val, insn_pc, count);
    mark_fp_dirty(builder, ctx);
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
    let canonical = const_f32(builder, super::fp_math::CANONICAL_F32);
    builder.ins().select(nan, canonical, value)
}

pub(crate) fn canonicalize_f64(builder: &mut FunctionBuilder, value: Value) -> Value {
    let nan = builder.ins().fcmp(FloatCC::Unordered, value, value);
    let canonical = const_f64(builder, super::fp_math::CANONICAL_F64);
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
            let nv = builder.ins().iconst(I64, super::fp_math::FFLAG_NV as i64);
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
            let nv = builder.ins().iconst(I64, super::fp_math::FFLAG_NV as i64);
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

pub(crate) fn emit_cbo(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    op: u8,
    rs1: u8,
    insn_pc: u64,
    count: usize,
) {
    match op {
        0..=2 => {}
        4 => {
            let base = load_reg(builder, ctx.state_ptr, rs1);
            let call = builder.ins().call(ctx.cbo_zero_ref, &[ctx.mem_ctx, base]);
            let status = builder.inst_results(call)[0];
            let zero = builder.ins().iconst(I64, 0);
            let faulted = builder.ins().icmp(IntCC::NotEqual, status, zero);
            let fault_block = builder.create_block();
            let cont_block = builder.create_block();
            builder
                .ins()
                .brif(faulted, fault_block, &[], cont_block, &[]);
            builder.switch_to_block(fault_block);
            builder.seal_block(fault_block);
            emit_exit_insn(builder, ctx.state_ptr, insn_pc, EXIT_FAULT, count, 0);
            builder.ins().jump(ctx.exit_block, &[]);
            builder.switch_to_block(cont_block);
            builder.seal_block(cont_block);
        }
        _ => emit_trap(builder, ctx, insn_pc, count),
    }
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
