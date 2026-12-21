//! Guest and FP memory-operation lowering helpers.

use super::*;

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
    // A fast direct-host store cannot invalidate a pending LR reservation or
    // bump the MTTCG store epoch; route stores through the helper whenever a
    // reservation is active.
    let reservation_ptr = builder
        .ins()
        .iadd_imm_s(ctx.state_ptr, i64::from(STATE_RESERVATION));
    let reservation = builder.ins().load(I64, memflags(), reservation_ptr, 0);
    let no_reservation = builder.ins().icmp_imm_s(IntCC::Equal, reservation, 0);
    let fast_ok = builder.ins().band(fast_ok, no_reservation);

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
