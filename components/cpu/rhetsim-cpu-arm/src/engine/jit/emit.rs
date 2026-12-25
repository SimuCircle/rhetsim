//! Cranelift IR emission helpers and instruction lowering dispatch.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I64, I8};
use cranelift_codegen::ir::{Block, FuncRef, InstBuilder, Value};
use cranelift_frontend::FunctionBuilder;

use crate::isa::decode::{Cond, Instruction, ShiftType, WriteBack};
use rhetsim_tcg::runtime::memflags;

use super::helpers::*;
use super::state::*;

mod fp_simd;
mod integer;
mod memory;
mod system;

#[derive(Clone, Copy)]
pub(super) struct EmitSite {
    pub(super) pc: u64,
    /// Instructions retired before this instruction in the block.
    pub(super) count: u64,
}

pub(super) struct EmitCtx {
    pub(super) state_ptr: Value,
    pub(super) mem_ctx: Value,
    pub(super) load_ref: FuncRef,
    pub(super) store_ref: FuncRef,
    pub(super) sdiv_ref: FuncRef,
    pub(super) udiv_ref: FuncRef,
    pub(super) fp_ref: FuncRef,
    pub(super) exit_block: Block,
}

fn iconst(builder: &mut FunctionBuilder, value: u64) -> Value {
    builder.ins().iconst(I64, value as i64)
}

fn load_state(builder: &mut FunctionBuilder, state_ptr: Value, offset: i32) -> Value {
    builder.ins().load(I64, memflags(), state_ptr, offset)
}

fn store_state(builder: &mut FunctionBuilder, state_ptr: Value, offset: i32, value: Value) {
    builder.ins().store(memflags(), value, state_ptr, offset);
}

fn load_gpr(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8) -> Value {
    if reg == 31 {
        iconst(builder, 0)
    } else {
        load_state(builder, state_ptr, (reg as i32) * 8)
    }
}

fn load_gpr_or_sp(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8) -> Value {
    if reg == 31 {
        load_state(builder, state_ptr, STATE_SP)
    } else {
        load_state(builder, state_ptr, (reg as i32) * 8)
    }
}

fn store_gpr(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8, value: Value) {
    if reg != 31 {
        store_state(builder, state_ptr, (reg as i32) * 8, value);
    }
}

fn store_gpr_or_sp(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8, value: Value) {
    if reg == 31 {
        store_state(builder, state_ptr, STATE_SP, value);
    } else {
        store_gpr(builder, state_ptr, reg, value);
    }
}

fn trunc(builder: &mut FunctionBuilder, value: Value, sf: bool) -> Value {
    if sf {
        value
    } else {
        builder.ins().band_imm_s(value, 0xFFFF_FFFF)
    }
}

pub(super) fn emit_exit_const(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    exit_pc: u64,
    reason: u64,
) {
    let pc = iconst(builder, exit_pc);
    store_state(builder, ctx.state_ptr, STATE_EXIT_PC, pc);
    let reason = iconst(builder, reason);
    store_state(builder, ctx.state_ptr, STATE_EXIT_REASON, reason);
}

fn emit_exit_value(builder: &mut FunctionBuilder, ctx: &EmitCtx, exit_pc: Value, reason: u64) {
    store_state(builder, ctx.state_ptr, STATE_EXIT_PC, exit_pc);
    let reason = iconst(builder, reason);
    store_state(builder, ctx.state_ptr, STATE_EXIT_REASON, reason);
}

fn call_fp_helper(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    tag: u64,
    a: Value,
    b: Value,
    c: Value,
    d: Value,
) -> Value {
    let tag = iconst(builder, tag);
    let call = builder
        .ins()
        .call(ctx.fp_ref, &[ctx.mem_ctx, tag, a, b, c, d]);
    builder.inst_results(call)[0]
}

pub(super) fn emit_barrier(builder: &mut FunctionBuilder, ctx: &EmitCtx) {
    let _ = call_fp_const(builder, ctx, FP_HELPER_BARRIER, 0, 0, 0, 0);
}

fn call_fp_const(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    tag: u64,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
) -> Value {
    let av = iconst(builder, a);
    let bv = iconst(builder, b);
    let cv = iconst(builder, c);
    let dv = iconst(builder, d);
    call_fp_helper(builder, ctx, tag, av, bv, cv, dv)
}

pub(super) fn emit_fp_mem_load(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    addr: Value,
    bytes: u64,
    reg: u8,
    site: EmitSite,
) {
    let reg_val = iconst(builder, u64::from(reg));
    let zero = iconst(builder, 0);
    if bytes == 16 {
        let lo = call_load(builder, ctx, addr, 8, site);
        let next = iconst(builder, 8);
        let hi_addr = builder.ins().iadd(addr, next);
        let hi = call_load(builder, ctx, hi_addr, 8, site);
        call_fp_helper(builder, ctx, FP_HELPER_SET_REG, reg_val, lo, hi, zero);
    } else {
        let value = call_load(builder, ctx, addr, bytes, site);
        call_fp_helper(builder, ctx, FP_HELPER_SET_REG, reg_val, value, zero, zero);
    }
}

pub(super) fn emit_fp_mem_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    addr: Value,
    bytes: u64,
    reg: u8,
    site: EmitSite,
) {
    let reg_val = iconst(builder, u64::from(reg));
    let zero = iconst(builder, 0);
    let one = iconst(builder, 1);
    if bytes == 16 {
        let lo = call_fp_helper(builder, ctx, FP_HELPER_GET_REG, reg_val, zero, zero, zero);
        call_store(builder, ctx, addr, 8, lo, site);
        let next = iconst(builder, 8);
        let hi_addr = builder.ins().iadd(addr, next);
        let hi = call_fp_helper(builder, ctx, FP_HELPER_GET_REG, reg_val, one, zero, zero);
        call_store(builder, ctx, hi_addr, 8, hi, site);
    } else {
        let value = call_fp_helper(builder, ctx, FP_HELPER_GET_REG, reg_val, zero, zero, zero);
        call_store(builder, ctx, addr, bytes, value, site);
    }
}

pub(super) fn emit_instruction(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn: Instruction,
    insn_pc: u64,
    count: u64,
) -> bool {
    if let Some(terminated) = integer::emit_integer(builder, ctx, insn, insn_pc) {
        return terminated;
    }
    if let Some(terminated) = memory::emit_memory(builder, ctx, insn, insn_pc, count) {
        return terminated;
    }
    if let Some(terminated) = system::emit_system(builder, ctx, insn, insn_pc) {
        return terminated;
    }
    if let Some(terminated) = fp_simd::emit_fp_simd(builder, ctx, insn, insn_pc) {
        return terminated;
    }
    false
}

fn emit_fault_check(builder: &mut FunctionBuilder, ctx: &EmitCtx, site: EmitSite) {
    let fault_ptr = builder.ins().iadd_imm_s(ctx.mem_ctx, 40);
    let fault = builder.ins().load(I64, memflags(), fault_ptr, 0);
    let zero = iconst(builder, 0);
    let faulted = builder.ins().icmp(IntCC::NotEqual, fault, zero);
    let fault_block = builder.create_block();
    let cont_block = builder.create_block();
    builder
        .ins()
        .brif(faulted, fault_block, &[], cont_block, &[]);
    builder.switch_to_block(fault_block);
    builder.seal_block(fault_block);
    emit_exit_const(builder, ctx, site.pc, EXIT_FAULT);
    let count = iconst(builder, site.count);
    store_state(builder, ctx.state_ptr, STATE_INSNS, count);
    builder.ins().jump(ctx.exit_block, &[]);
    builder.switch_to_block(cont_block);
    builder.seal_block(cont_block);
}

pub(super) fn call_load(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    addr: Value,
    size: u64,
    site: EmitSite,
) -> Value {
    let size = iconst(builder, size);
    let call = builder.ins().call(ctx.load_ref, &[ctx.mem_ctx, addr, size]);
    let raw = builder.inst_results(call)[0];
    emit_fault_check(builder, ctx, site);
    raw
}

pub(super) fn call_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    addr: Value,
    size: u64,
    value: Value,
    site: EmitSite,
) {
    let size = iconst(builder, size);
    let _ = builder
        .ins()
        .call(ctx.store_ref, &[ctx.mem_ctx, addr, size, value]);
    emit_fault_check(builder, ctx, site);
}

fn address(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    rn: u8,
    offset: i64,
    wb: WriteBack,
) -> (Value, Option<Value>) {
    let base = load_gpr_or_sp(builder, ctx.state_ptr, rn);
    match wb {
        WriteBack::None => (builder.ins().iadd_imm_s(base, offset), None),
        WriteBack::Pre => {
            let addr = builder.ins().iadd_imm_s(base, offset);
            (addr, Some(addr))
        }
        WriteBack::Post => (base, Some(builder.ins().iadd_imm_s(base, offset))),
    }
}

#[derive(Clone, Copy)]
struct LoadEmit {
    rt: u8,
    rn: u8,
    offset: i64,
    wb: WriteBack,
    size: u64,
    sign_extend: bool,
}

fn emit_load(builder: &mut FunctionBuilder, ctx: &EmitCtx, op: LoadEmit, site: EmitSite) {
    let LoadEmit {
        rt,
        rn,
        offset,
        wb,
        size,
        sign_extend,
    } = op;
    let (addr, writeback) = address(builder, ctx, rn, offset, wb);
    let mut value = call_load(builder, ctx, addr, size, site);
    if sign_extend {
        value = builder.ins().ishl_imm_s(value, 32);
        value = builder.ins().sshr_imm_s(value, 32);
    } else if size < 8 {
        value = builder.ins().band_imm_s(
            value,
            if size == 4 {
                0xFFFF_FFFF
            } else {
                (1i64 << (size * 8)) - 1
            },
        );
    }
    store_gpr(builder, ctx.state_ptr, rt, value);
    if let Some(value) = writeback {
        store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    rt: u8,
    rn: u8,
    offset: i64,
    wb: WriteBack,
    size: u64,
    site: EmitSite,
) {
    let (addr, writeback) = address(builder, ctx, rn, offset, wb);
    let value = load_gpr(builder, ctx.state_ptr, rt);
    call_store(builder, ctx, addr, size, value, site);
    if let Some(value) = writeback {
        store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
    }
}

fn shifted(
    builder: &mut FunctionBuilder,
    value: Value,
    shift: ShiftType,
    amount: u8,
    sf: bool,
) -> Value {
    let amount = (amount as u32 % if sf { 64 } else { 32 }) as i64;
    let value = trunc(builder, value, sf);
    match shift {
        ShiftType::Lsl => builder.ins().ishl_imm_s(value, amount),
        ShiftType::Lsr => builder.ins().ushr_imm_s(value, amount),
        ShiftType::Asr => {
            let value = sign_extend_for_asr(builder, value, sf);
            builder.ins().sshr_imm_s(value, amount)
        }
        ShiftType::Ror => value,
    }
}

fn sign_extend_for_asr(builder: &mut FunctionBuilder, value: Value, sf: bool) -> Value {
    if sf {
        value
    } else {
        let shifted = builder.ins().ishl_imm_s(value, 32);
        builder.ins().sshr_imm_s(shifted, 32)
    }
}

fn emit_add_flags(builder: &mut FunctionBuilder, ctx: &EmitCtx, a: Value, b: Value, sf: bool) {
    let a = trunc(builder, a, sf);
    let b = trunc(builder, b, sf);
    let raw = builder.ins().iadd(a, b);
    let result = trunc(builder, raw, sf);
    let bit = if sf { 63 } else { 31 };
    let shifted = builder.ins().ushr_imm_s(result, bit);
    let n = builder.ins().band_imm_s(shifted, 1);
    let z_bool = builder.ins().icmp_imm_s(IntCC::Equal, result, 0);
    let z = builder.ins().uextend(I64, z_bool);
    let c_bool = builder.ins().icmp(IntCC::UnsignedLessThan, result, a);
    let c = builder.ins().uextend(I64, c_bool);
    let not_b = builder.ins().bnot(b);
    let xor_ab = builder.ins().bxor(a, not_b);
    let xor_ar = builder.ins().bxor(a, result);
    let overflow = builder.ins().band(xor_ab, xor_ar);
    let shifted = builder.ins().ushr_imm_s(overflow, bit);
    let v = builder.ins().band_imm_s(shifted, 1);
    store_nzcv(builder, ctx, n, z, c, v);
}

fn emit_sub_flags(builder: &mut FunctionBuilder, ctx: &EmitCtx, a: Value, b: Value, sf: bool) {
    let a = trunc(builder, a, sf);
    let b = trunc(builder, b, sf);
    let raw = builder.ins().isub(a, b);
    let result = trunc(builder, raw, sf);
    let bit = if sf { 63 } else { 31 };
    let shifted = builder.ins().ushr_imm_s(result, bit);
    let n = builder.ins().band_imm_s(shifted, 1);
    let z_bool = builder.ins().icmp_imm_s(IntCC::Equal, result, 0);
    let z = builder.ins().uextend(I64, z_bool);
    let c_bool = builder.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, a, b);
    let c = builder.ins().uextend(I64, c_bool);
    let xor_ab = builder.ins().bxor(a, b);
    let xor_ar = builder.ins().bxor(a, result);
    let overflow = builder.ins().band(xor_ab, xor_ar);
    let shifted = builder.ins().ushr_imm_s(overflow, bit);
    let v = builder.ins().band_imm_s(shifted, 1);
    store_nzcv(builder, ctx, n, z, c, v);
}

fn emit_logic_flags(builder: &mut FunctionBuilder, ctx: &EmitCtx, result: Value, sf: bool) {
    let bit = if sf { 63 } else { 31 };
    let shifted = builder.ins().ushr_imm_s(result, bit);
    let n = builder.ins().band_imm_s(shifted, 1);
    let z_bool = builder.ins().icmp_imm_s(IntCC::Equal, result, 0);
    let z = builder.ins().uextend(I64, z_bool);
    let zero = iconst(builder, 0);
    store_nzcv(builder, ctx, n, z, zero, zero);
}

fn store_nzcv(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    n: Value,
    z: Value,
    c: Value,
    v: Value,
) {
    let n = builder.ins().ishl_imm_s(n, 31);
    let z = builder.ins().ishl_imm_s(z, 30);
    let c = builder.ins().ishl_imm_s(c, 29);
    let v = builder.ins().ishl_imm_s(v, 28);
    let nz = builder.ins().bor(n, z);
    let cv = builder.ins().bor(c, v);
    let value = builder.ins().bor(nz, cv);
    store_state(builder, ctx.state_ptr, STATE_NZCV, value);
}

fn cond_value(builder: &mut FunctionBuilder, ctx: &EmitCtx, cond: Cond) -> Value {
    let nzcv = load_state(builder, ctx.state_ptr, STATE_NZCV);
    let shifted = builder.ins().ushr_imm_s(nzcv, 31);
    let n = builder.ins().band_imm_s(shifted, 1);
    let shifted = builder.ins().ushr_imm_s(nzcv, 30);
    let z = builder.ins().band_imm_s(shifted, 1);
    let shifted = builder.ins().ushr_imm_s(nzcv, 29);
    let c = builder.ins().band_imm_s(shifted, 1);
    let shifted = builder.ins().ushr_imm_s(nzcv, 28);
    let v = builder.ins().band_imm_s(shifted, 1);
    let n = builder.ins().icmp_imm_s(IntCC::NotEqual, n, 0);
    let z = builder.ins().icmp_imm_s(IntCC::NotEqual, z, 0);
    let c = builder.ins().icmp_imm_s(IntCC::NotEqual, c, 0);
    let v = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
    // Conditions are I8 booleans; bitwise NOT would leave 0xFE for false.
    let ne = builder.ins().bxor_imm_s(z, 1);
    let cc = builder.ins().bxor_imm_s(c, 1);
    let pl = builder.ins().bxor_imm_s(n, 1);
    let vc = builder.ins().bxor_imm_s(v, 1);
    match cond {
        Cond::Eq => z,
        Cond::Ne => ne,
        Cond::Cs => c,
        Cond::Cc => cc,
        Cond::Mi => n,
        Cond::Pl => pl,
        Cond::Vs => v,
        Cond::Vc => vc,
        Cond::Hi => builder.ins().band(c, ne),
        Cond::Ls => builder.ins().bor(cc, z),
        Cond::Ge => builder.ins().icmp(IntCC::Equal, n, v),
        Cond::Lt => {
            let ge = builder.ins().icmp(IntCC::Equal, n, v);
            builder.ins().bxor_imm_s(ge, 1)
        }
        Cond::Gt => {
            let ge = builder.ins().icmp(IntCC::Equal, n, v);
            builder.ins().band(ne, ge)
        }
        Cond::Le => {
            let ge = builder.ins().icmp(IntCC::Equal, n, v);
            let lt = builder.ins().bxor_imm_s(ge, 1);
            builder.ins().bor(z, lt)
        }
        Cond::Al | Cond::Nv => builder.ins().iconst(I8, 1),
    }
}
