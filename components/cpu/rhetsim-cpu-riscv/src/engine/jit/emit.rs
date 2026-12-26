//! Cranelift IR emission helpers and instruction lowering dispatch.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee32, Ieee64};
use cranelift_codegen::ir::types::*;
use cranelift_codegen::ir::{Block, BlockArg, FuncRef, InstBuilder, Value};
use cranelift_frontend::{FunctionBuilder, Variable};

use crate::isa::decode::Instruction;
use rhetsim_tcg::runtime::{
    memflags, CHAIN_INDIRECT_SLOTS, CHAIN_SLOT_ENTRY_OFFSET, CHAIN_SLOT_GENERATION_OFFSET,
    CHAIN_SLOT_INSNS_OFFSET, CHAIN_SLOT_SIZE, CHAIN_SLOT_TARGET_PC_OFFSET,
    HELPER_CHAIN_GENERATION_OFFSET, HELPER_CHAIN_IRQ_STEPS_OFFSET, HELPER_CHAIN_MISS_PC_OFFSET,
    HELPER_CHAIN_MISS_SLOT_OFFSET, HELPER_CHAIN_NEXT_ENTRY_OFFSET, HELPER_CHAIN_SLOTS_OFFSET,
    HELPER_CHAIN_STEPS_OFFSET,
};

use super::state::*;

mod fp;
mod fp_op;
mod instruction;
mod integer;
mod memory;

pub(crate) use fp::*;
pub(crate) use fp_op::*;
pub(crate) use instruction::emit_instruction;
pub(crate) use integer::*;
pub(crate) use memory::*;

/// JIT V2 register-residency state: one Cranelift variable per integer GPR.
///
/// `written` is the bitmask of GPRs written anywhere in the translation block;
/// those variables are flushed to `JitCpuState.regs` on every exit path.
#[derive(Clone, Copy)]
pub(crate) struct RegVars {
    pub(crate) vars: [Variable; 32],
    pub(crate) touched: u32,
    pub(crate) written: u32,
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
    pub(crate) amo_ref: FuncRef,
    pub(crate) clmul_refs: [FuncRef; 3],
    pub(crate) fp_begin_ref: FuncRef,
    pub(crate) fp_end_ref: FuncRef,
    pub(crate) fcvt_to_int_ref: FuncRef,
    pub(crate) fcvt_from_int_ref: FuncRef,
    pub(crate) fcvt_fmt_ref: FuncRef,
    /// `None` = JIT V1 (GPRs live in `JitCpuState.regs` memory);
    /// `Some` = JIT V2 (GPRs cached in Cranelift variables / host registers).
    pub(crate) reg_vars: Option<RegVars>,
    /// JIT V2.2: this block participates in chained dispatch accounting at
    /// block-end exits.
    pub(crate) chain: bool,
    /// First chain slot owned by this block (used for direct block-end exits).
    /// `None` for V1, chain-disabled engines, and FP blocks that must return
    /// to the runtime to flush host FP state.
    pub(crate) chain_slot_base: Option<u32>,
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

/// One decoded instruction and its block-local translation coordinates.
#[derive(Clone, Copy)]
pub(crate) struct EmitInsn<'a> {
    pub(crate) insn: &'a Instruction,
    pub(crate) insn_pc: u64,
    pub(crate) insn_size: u64,
    pub(crate) idx: usize,
    pub(crate) raw: u32,
    pub(crate) smp: bool,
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

pub(crate) fn load_reg(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    reg: u8,
) -> cranelift_codegen::ir::Value {
    if reg == 0 {
        builder.ins().iconst(I64, 0)
    } else if let Some(rv) = ctx.reg_vars {
        builder.use_var(rv.vars[reg as usize])
    } else {
        builder
            .ins()
            .load(I64, memflags(), ctx.state_ptr, (reg as i32) * 8)
    }
}

pub(crate) fn store_rd(builder: &mut FunctionBuilder, ctx: &EmitCtx, rd: u8, val: Value) {
    if rd == 0 {
        return;
    }
    if let Some(rv) = ctx.reg_vars {
        builder.def_var(rv.vars[rd as usize], val);
    } else {
        builder
            .ins()
            .store(memflags(), val, ctx.state_ptr, (rd as i32) * 8);
    }
}

/// Write back every GPR that may have been modified by this block. V1 is a
/// no-op (writes go directly to state memory); V2 flushes the defined
/// Cranelift variables so all exit paths observe the same register file.
pub(crate) fn flush_regs(builder: &mut FunctionBuilder, ctx: &EmitCtx) {
    let Some(rv) = ctx.reg_vars else {
        return;
    };
    let mut mask = rv.written & !1u32;
    while mask != 0 {
        let reg = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        if reg >= 32 {
            continue;
        }
        let val = builder.use_var(rv.vars[reg]);
        builder
            .ins()
            .store(memflags(), val, ctx.state_ptr, (reg as i32) * 8);
    }
}

/// Decrement the chained-run budget counters for a block-end exit, returning
/// the updated `(steps, irq_steps)` values when chaining is compiled in.
fn emit_chain_account_values(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    count: usize,
) -> Option<(Value, Value)> {
    if !ctx.chain {
        return None;
    }
    let delta = -(count as i64);
    let steps = builder
        .ins()
        .load(I64, memflags(), ctx.mem_ctx, HELPER_CHAIN_STEPS_OFFSET);
    let steps = builder.ins().iadd_imm_s(steps, delta);
    builder
        .ins()
        .store(memflags(), steps, ctx.mem_ctx, HELPER_CHAIN_STEPS_OFFSET);
    let irq = builder
        .ins()
        .load(I64, memflags(), ctx.mem_ctx, HELPER_CHAIN_IRQ_STEPS_OFFSET);
    let irq = builder.ins().iadd_imm_s(irq, delta);
    builder
        .ins()
        .store(memflags(), irq, ctx.mem_ctx, HELPER_CHAIN_IRQ_STEPS_OFFSET);
    Some((steps, irq))
}

/// Decrement the chained-run budget counters for a slow block-end exit.
fn emit_chain_account(builder: &mut FunctionBuilder, ctx: &EmitCtx, count: usize) {
    let _ = emit_chain_account_values(builder, ctx, count);
}

/// Tell the trampoline to return to the runtime after this block.
fn emit_chain_return_zero(builder: &mut FunctionBuilder, ctx: &EmitCtx) {
    if !ctx.chain {
        return;
    }
    let zero = builder.ins().iconst(I64, 0);
    builder.ins().store(
        memflags(),
        zero,
        ctx.mem_ctx,
        HELPER_CHAIN_NEXT_ENTRY_OFFSET,
    );
}

/// Block-end exit that either jumps to a validated chain target (via the
/// runtime trampoline) or records the target PC for runtime resolution.
fn emit_chain_slot_exit(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc_val: Value,
    count: usize,
    slot_index: u32,
    check_target_pc: bool,
) {
    debug_assert!(ctx.chain && ctx.chain_slot_base.is_some());
    flush_regs(builder, ctx);
    let (steps, irq) = emit_chain_account_values(builder, ctx, count)
        .expect("chain dispatch requires chain accounting");

    let slots_base = builder
        .ins()
        .load(I64, memflags(), ctx.mem_ctx, HELPER_CHAIN_SLOTS_OFFSET);
    let slot_ptr = builder
        .ins()
        .iadd_imm_s(slots_base, i64::from(slot_index) * CHAIN_SLOT_SIZE);
    let entry = builder
        .ins()
        .load(I64, memflags(), slot_ptr, CHAIN_SLOT_ENTRY_OFFSET);
    let slot_gen = builder
        .ins()
        .load(I64, memflags(), slot_ptr, CHAIN_SLOT_GENERATION_OFFSET);
    let target_insns = builder
        .ins()
        .load(I64, memflags(), slot_ptr, CHAIN_SLOT_INSNS_OFFSET);
    let ctx_gen = builder
        .ins()
        .load(I64, memflags(), ctx.mem_ctx, HELPER_CHAIN_GENERATION_OFFSET);

    let zero = builder.ins().iconst(I64, 0);
    let entry_ok = builder.ins().icmp(IntCC::NotEqual, entry, zero);
    let gen_ok = builder.ins().icmp(IntCC::Equal, slot_gen, ctx_gen);
    let slot_ok = builder.ins().band(entry_ok, gen_ok);
    let slot_ok = if check_target_pc {
        let slot_pc = builder
            .ins()
            .load(I64, memflags(), slot_ptr, CHAIN_SLOT_TARGET_PC_OFFSET);
        let pc_ok = builder.ins().icmp(IntCC::Equal, slot_pc, pc_val);
        builder.ins().band(slot_ok, pc_ok)
    } else {
        slot_ok
    };
    let budget_ok = builder
        .ins()
        .icmp(IntCC::SignedGreaterThanOrEqual, steps, target_insns);
    let irq_ok = builder.ins().icmp(IntCC::SignedGreaterThan, irq, zero);
    let budget_irq_ok = builder.ins().band(budget_ok, irq_ok);
    let can_chain = builder.ins().band(slot_ok, budget_irq_ok);

    let hit_block = builder.create_block();
    let slow_block = builder.create_block();
    builder
        .ins()
        .brif(can_chain, hit_block, &[], slow_block, &[]);

    builder.switch_to_block(hit_block);
    builder.seal_block(hit_block);
    builder.ins().store(
        memflags(),
        entry,
        ctx.mem_ctx,
        HELPER_CHAIN_NEXT_ENTRY_OFFSET,
    );
    builder.ins().jump(ctx.exit_block, &[]);

    builder.switch_to_block(slow_block);
    builder.seal_block(slow_block);
    let zero = builder.ins().iconst(I64, 0);
    builder.ins().store(
        memflags(),
        zero,
        ctx.mem_ctx,
        HELPER_CHAIN_NEXT_ENTRY_OFFSET,
    );
    let miss_slot_const = builder.ins().iconst(I64, i64::from(slot_index) + 1);
    let miss_slot = builder.ins().select(slot_ok, zero, miss_slot_const);
    builder.ins().store(
        memflags(),
        miss_slot,
        ctx.mem_ctx,
        HELPER_CHAIN_MISS_SLOT_OFFSET,
    );
    let miss_pc = builder.ins().select(slot_ok, zero, pc_val);
    builder.ins().store(
        memflags(),
        miss_pc,
        ctx.mem_ctx,
        HELPER_CHAIN_MISS_PC_OFFSET,
    );
    let exit_val = builder.ins().iconst(I64, EXIT_BLOCK_END as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264);
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256);
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288);
    builder.ins().jump(ctx.exit_block, &[]);
}

pub(crate) fn emit_chain_exit_with_pc(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc: u64,
    count: usize,
    slot_index: u32,
) {
    let pc_val = builder.ins().iconst(I64, pc as i64);
    emit_chain_slot_exit(builder, ctx, pc_val, count, slot_index, false);
}

/// Indirect/return block-end exit with an associative pc-keyed inline cache.
///
/// Each indirect block owns [`CHAIN_INDIRECT_SLOTS`] chain slots. Generated
/// code probes them in order for a generation-valid entry whose target PC and
/// instruction count fit the remaining budget/IRQ window. On a miss the slow
/// path reports the first empty slot (or a PC-hashed victim) so the runtime
/// can patch the resolved target without resetting the whole cache.
pub(crate) fn emit_indirect_chain_exit(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc_val: Value,
    count: usize,
    slot_base: u32,
) {
    debug_assert!(ctx.chain && ctx.chain_slot_base.is_some());
    flush_regs(builder, ctx);
    let (steps, irq) = emit_chain_account_values(builder, ctx, count)
        .expect("chain dispatch requires chain accounting");

    let slots_base = builder
        .ins()
        .load(I64, memflags(), ctx.mem_ctx, HELPER_CHAIN_SLOTS_OFFSET);
    let ctx_gen = builder
        .ins()
        .load(I64, memflags(), ctx.mem_ctx, HELPER_CHAIN_GENERATION_OFFSET);
    let zero = builder.ins().iconst(I64, 0);
    let irq_ok = builder.ins().icmp(IntCC::SignedGreaterThan, irq, zero);

    let indirect_slots = CHAIN_INDIRECT_SLOTS as i64;
    let probe_slot = |builder: &mut FunctionBuilder, index: u32| {
        let slot_ptr = builder
            .ins()
            .iadd_imm_s(slots_base, i64::from(index) * CHAIN_SLOT_SIZE);
        let entry = builder
            .ins()
            .load(I64, memflags(), slot_ptr, CHAIN_SLOT_ENTRY_OFFSET);
        let slot_gen = builder
            .ins()
            .load(I64, memflags(), slot_ptr, CHAIN_SLOT_GENERATION_OFFSET);
        let target_insns = builder
            .ins()
            .load(I64, memflags(), slot_ptr, CHAIN_SLOT_INSNS_OFFSET);
        let slot_pc = builder
            .ins()
            .load(I64, memflags(), slot_ptr, CHAIN_SLOT_TARGET_PC_OFFSET);
        (entry, slot_gen, target_insns, slot_pc)
    };

    for i in 0..CHAIN_INDIRECT_SLOTS {
        let index = slot_base + i;
        let (entry, slot_gen, target_insns, slot_pc) = probe_slot(builder, index);
        let entry_ok = builder.ins().icmp(IntCC::NotEqual, entry, zero);
        let gen_ok = builder.ins().icmp(IntCC::Equal, slot_gen, ctx_gen);
        let pc_ok = builder.ins().icmp(IntCC::Equal, slot_pc, pc_val);
        let slot_ok = builder.ins().band(entry_ok, gen_ok);
        let slot_ok = builder.ins().band(slot_ok, pc_ok);
        let budget_ok = builder
            .ins()
            .icmp(IntCC::SignedGreaterThanOrEqual, steps, target_insns);
        let budget_irq_ok = builder.ins().band(budget_ok, irq_ok);
        let can_chain = builder.ins().band(slot_ok, budget_irq_ok);

        let hit_block = builder.create_block();
        let next_block = builder.create_block();
        builder
            .ins()
            .brif(can_chain, hit_block, &[], next_block, &[]);

        builder.switch_to_block(hit_block);
        builder.seal_block(hit_block);
        builder.ins().store(
            memflags(),
            entry,
            ctx.mem_ctx,
            HELPER_CHAIN_NEXT_ENTRY_OFFSET,
        );
        builder.ins().jump(ctx.exit_block, &[]);

        builder.switch_to_block(next_block);
        builder.seal_block(next_block);
    }

    // Slow path: all probe blocks flow here. Determine whether any slot
    // already matches pc_val (then the exit is only due to budget/IRQ limits
    // and must not reload the slot), otherwise pick an empty slot first or a
    // PC-hashed victim.
    let hash_mask = builder.ins().iconst(I64, indirect_slots - 1);
    let hash_shift = builder.ins().ushr_imm_s(pc_val, 4);
    let mut victim = builder.ins().band(hash_shift, hash_mask);
    let mut any_match = builder.ins().iconst(I8, 0);
    for i in 0..CHAIN_INDIRECT_SLOTS {
        let index = slot_base + i;
        let (entry, slot_gen, _, slot_pc) = probe_slot(builder, index);
        let entry_ok = builder.ins().icmp(IntCC::NotEqual, entry, zero);
        let gen_ok = builder.ins().icmp(IntCC::Equal, slot_gen, ctx_gen);
        let occupied = builder.ins().band(entry_ok, gen_ok);
        let matched = {
            let pc_ok = builder.ins().icmp(IntCC::Equal, slot_pc, pc_val);
            builder.ins().band(occupied, pc_ok)
        };
        any_match = builder.ins().bor(any_match, matched);
        // Prefer the lowest-index unoccupied slot.
        let index_i64 = i as i64;
        let slot_index_val = builder.ins().iconst(I64, index_i64);
        let empty = {
            let false_val = builder.ins().iconst(I8, 0);
            builder.ins().icmp(IntCC::Equal, occupied, false_val)
        };
        victim = builder.ins().select(empty, slot_index_val, victim);
    }
    let miss_slot_value = builder.ins().iadd_imm_s(victim, i64::from(slot_base) + 1);
    let zero = builder.ins().iconst(I64, 0);
    let zero_bool = builder.ins().iconst(I8, 0);
    let any_match_bool = builder.ins().icmp(IntCC::NotEqual, any_match, zero_bool);
    let miss_slot = builder.ins().select(any_match_bool, zero, miss_slot_value);
    builder.ins().store(
        memflags(),
        miss_slot,
        ctx.mem_ctx,
        HELPER_CHAIN_MISS_SLOT_OFFSET,
    );
    let miss_pc = builder.ins().select(any_match_bool, zero, pc_val);
    builder.ins().store(
        memflags(),
        miss_pc,
        ctx.mem_ctx,
        HELPER_CHAIN_MISS_PC_OFFSET,
    );
    builder.ins().store(
        memflags(),
        zero,
        ctx.mem_ctx,
        HELPER_CHAIN_NEXT_ENTRY_OFFSET,
    );
    let exit_val = builder.ins().iconst(I64, EXIT_BLOCK_END as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264);
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256);
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288);
    builder.ins().jump(ctx.exit_block, &[]);
}

pub(crate) fn emit_exit_with_pc(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc: u64,
    reason: u64,
    count: usize,
) {
    flush_regs(builder, ctx);
    emit_chain_account(builder, ctx, count);
    let pc_val = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256); // offset 32*8
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264); // offset 33*8
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288); // offset 36*8
    emit_chain_return_zero(builder, ctx);
}

/// Dynamic-PC variant used by `jalr` (and similar computed targets).
pub(crate) fn emit_exit_with_pc_value(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc_val: Value,
    reason: u64,
    count: usize,
) {
    flush_regs(builder, ctx);
    emit_chain_account(builder, ctx, count);
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256);
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264);
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288);
    emit_chain_return_zero(builder, ctx);
}

pub(crate) fn emit_exit_insn(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc: u64,
    reason: u64,
    count: usize,
    raw_insn: u32,
) {
    flush_regs(builder, ctx);
    let pc_val = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256);
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264);
    // exit_pc at offset 34*8=272
    let exit_pc = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), exit_pc, ctx.state_ptr, 272);
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288);
    if raw_insn != 0 {
        let raw_val = builder.ins().iconst(I64, raw_insn as i64);
        builder.ins().store(memflags(), raw_val, ctx.state_ptr, 296); // 37*8
    }
    emit_chain_return_zero(builder, ctx);
}

pub(crate) fn emit_trap(builder: &mut FunctionBuilder, ctx: &EmitCtx, insn_pc: u64, count: usize) {
    emit_exit_insn(builder, ctx, insn_pc, EXIT_TRAP, count, 0);
    builder.ins().jump(ctx.exit_block, &[]);
    let next = builder.create_block();
    builder.switch_to_block(next);
    builder.seal_block(next);
    // V2: the continuation after an unconditional trap is unreachable but
    // still emitted by the instruction stream. Define the touched variables
    // (dummy values; architecturally dead) so Cranelift's variable resolver
    // does not see an undefined use in this predecessor-less block.
    if let Some(rv) = ctx.reg_vars {
        let zero = builder.ins().iconst(I64, 0);
        let mut mask = rv.touched & !1u32;
        while mask != 0 {
            let reg = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if reg < 32 {
                builder.def_var(rv.vars[reg], zero);
            }
        }
    }
}
