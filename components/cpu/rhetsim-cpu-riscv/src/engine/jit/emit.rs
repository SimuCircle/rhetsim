//! Cranelift IR emission helpers and instruction lowering dispatch.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee32, Ieee64};
use cranelift_codegen::ir::types::*;
use cranelift_codegen::ir::{Block, BlockArg, FuncRef, InstBuilder, Value};
use cranelift_frontend::{FunctionBuilder, Variable};

use crate::isa::decode::Instruction;
use rhetsim_tcg::runtime::memflags;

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
    pub(crate) clmul_refs: [FuncRef; 3],
    pub(crate) fp_begin_ref: FuncRef,
    pub(crate) fp_end_ref: FuncRef,
    pub(crate) fcvt_to_int_ref: FuncRef,
    pub(crate) fcvt_from_int_ref: FuncRef,
    pub(crate) fcvt_fmt_ref: FuncRef,
    /// `None` = JIT V1 (GPRs live in `JitCpuState.regs` memory);
    /// `Some` = JIT V2 (GPRs cached in Cranelift variables / host registers).
    pub(crate) reg_vars: Option<RegVars>,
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

pub(crate) fn emit_exit_with_pc(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    pc: u64,
    reason: u64,
    count: usize,
) {
    flush_regs(builder, ctx);
    let pc_val = builder.ins().iconst(I64, pc as i64);
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256); // offset 32*8
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264); // offset 33*8
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288); // offset 36*8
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
    builder.ins().store(memflags(), pc_val, ctx.state_ptr, 256);
    let exit_val = builder.ins().iconst(I64, reason as i64);
    builder
        .ins()
        .store(memflags(), exit_val, ctx.state_ptr, 264);
    let cnt = builder.ins().iconst(I64, count as i64);
    builder.ins().store(memflags(), cnt, ctx.state_ptr, 288);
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
