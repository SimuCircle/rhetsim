//! Load/store, atomic, and cache instruction lowering.

use super::*;

pub(super) fn emit_memory(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn: Instruction,
    insn_pc: u64,
    count: u64,
) -> Option<bool> {
    let site = EmitSite { pc: insn_pc, count };
    match insn {
        Instruction::LdrImm {
            sf,
            rt,
            rn,
            offset,
            wb,
        } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: if sf { 8 } else { 4 },
                    sign_extend: false,
                },
                site,
            );
        }
        Instruction::StrImm {
            sf,
            rt,
            rn,
            offset,
            wb,
        } => {
            emit_store(
                builder,
                ctx,
                rt,
                rn,
                offset,
                wb,
                if sf { 8 } else { 4 },
                site,
            );
        }
        Instruction::LdrbImm { rt, rn, offset, wb } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: 1,
                    sign_extend: false,
                },
                site,
            );
        }
        Instruction::StrbImm { rt, rn, offset, wb } => {
            emit_store(builder, ctx, rt, rn, offset, wb, 1, site);
        }
        Instruction::LdrhImm { rt, rn, offset, wb } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: 2,
                    sign_extend: false,
                },
                site,
            );
        }
        Instruction::StrhImm { rt, rn, offset, wb } => {
            emit_store(builder, ctx, rt, rn, offset, wb, 2, site);
        }
        Instruction::LdrswImm { rt, rn, offset, wb } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: 4,
                    sign_extend: true,
                },
                site,
            );
        }
        Instruction::LdrLit { sf, rt, offset } => {
            let addr = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let value = call_load(builder, ctx, addr, if sf { 8 } else { 4 }, site);
            let value = trunc(builder, value, sf);
            store_gpr(builder, ctx.state_ptr, rt, value);
        }
        Instruction::Ldp {
            sf,
            rt,
            rt2,
            rn,
            offset,
            wb,
        } => {
            let size = if sf { 8 } else { 4 };
            let (addr, writeback) = address(builder, ctx, rn, offset, wb);
            let first = call_load(builder, ctx, addr, size, site);
            let second_addr = builder.ins().iadd_imm_s(addr, size as i64);
            let second = call_load(builder, ctx, second_addr, size, site);
            let first = trunc(builder, first, sf);
            let second = trunc(builder, second, sf);
            store_gpr(builder, ctx.state_ptr, rt, first);
            store_gpr(builder, ctx.state_ptr, rt2, second);
            if let Some(value) = writeback {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::Stp {
            sf,
            rt,
            rt2,
            rn,
            offset,
            wb,
        } => {
            let size = if sf { 8 } else { 4 };
            let (addr, writeback) = address(builder, ctx, rn, offset, wb);
            let first = load_gpr(builder, ctx.state_ptr, rt);
            call_store(builder, ctx, addr, size, first, site);
            let second_addr = builder.ins().iadd_imm_s(addr, size as i64);
            let second = load_gpr(builder, ctx.state_ptr, rt2);
            call_store(builder, ctx, second_addr, size, second, site);
            if let Some(value) = writeback {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpLdr {
            bytes,
            rt,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_load(builder, ctx, addr, u64::from(bytes), rt, site);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpStr {
            bytes,
            rt,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_store(builder, ctx, addr, u64::from(bytes), rt, site);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpLdp {
            bytes,
            rt,
            rt2,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_load(builder, ctx, addr, u64::from(bytes), rt, site);
            let step = iconst(builder, u64::from(bytes));
            let second = builder.ins().iadd(addr, step);
            emit_fp_mem_load(builder, ctx, second, u64::from(bytes), rt2, site);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpStp {
            bytes,
            rt,
            rt2,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_store(builder, ctx, addr, u64::from(bytes), rt, site);
            let step = iconst(builder, u64::from(bytes));
            let second = builder.ins().iadd(addr, step);
            emit_fp_mem_store(builder, ctx, second, u64::from(bytes), rt2, site);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::NeonLd1 {
            q,
            rt,
            size: _,
            rn,
            post,
            post_rm,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let bytes = if q { 16u64 } else { 8u64 };
            emit_fp_mem_load(builder, ctx, addr, bytes, rt, site);
            if post {
                let offset = if post_rm == 31 {
                    iconst(builder, bytes)
                } else {
                    load_gpr_or_sp(builder, ctx.state_ptr, post_rm)
                };
                let updated = builder.ins().iadd(addr, offset);
                store_gpr_or_sp(builder, ctx.state_ptr, rn, updated);
            }
        }
        Instruction::NeonSt1 {
            q,
            rt,
            size: _,
            rn,
            post,
            post_rm,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let bytes = if q { 16u64 } else { 8u64 };
            emit_fp_mem_store(builder, ctx, addr, bytes, rt, site);
            if post {
                let offset = if post_rm == 31 {
                    iconst(builder, bytes)
                } else {
                    load_gpr_or_sp(builder, ctx.state_ptr, post_rm)
                };
                let updated = builder.ins().iadd(addr, offset);
                store_gpr_or_sp(builder, ctx.state_ptr, rn, updated);
            }
        }
        Instruction::Atomic {
            size,
            acquire,
            release,
            rs,
            op,
            rn,
            rt,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let operand = load_gpr(builder, ctx.state_ptr, rs);
            let flags = (u64::from(acquire) << 16) | (u64::from(release) << 17);
            let packed = u64::from(size) | ((op as u64) << 8) | flags;
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            let old = call_fp_helper(builder, ctx, FP_HELPER_ATOMIC, packed, addr, operand, zero);
            emit_fault_check(builder, ctx, site);
            store_gpr(builder, ctx.state_ptr, rt, old);
        }
        Instruction::Cas {
            size,
            acquire,
            release,
            rs,
            rt,
            rn,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let expected = load_gpr(builder, ctx.state_ptr, rs);
            let new = load_gpr(builder, ctx.state_ptr, rt);
            let flags = (u64::from(acquire) << 16) | (u64::from(release) << 17);
            let size_val = iconst(builder, u64::from(size) | flags);
            let old = call_fp_helper(builder, ctx, FP_HELPER_CAS, size_val, addr, expected, new);
            emit_fault_check(builder, ctx, site);
            store_gpr(builder, ctx.state_ptr, rs, old);
        }
        Instruction::Ldapr { size, rt, rn } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let value = call_load(builder, ctx, addr, u64::from(size), site);
            emit_barrier(builder, ctx);
            store_gpr(builder, ctx.state_ptr, rt, value);
        }
        Instruction::CacheOp { op1, crm, op2, rt } => {
            if op1 == 3 && crm == 4 && op2 == 1 {
                let addr = load_gpr(builder, ctx.state_ptr, rt);
                let zero = iconst(builder, 0);
                let _ = call_fp_helper(builder, ctx, FP_HELPER_DC_ZVA, addr, zero, zero, zero);
                emit_fault_check(builder, ctx, site);
            }
            // Other DC maintenance operations are no-ops for the coherent model.
        }
        _ => return None,
    }
    Some(false)
}
