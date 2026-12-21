//! Branch, system-register, and exception instruction lowering.

use super::*;
use crate::isa::sysreg::{
    SYSREG_DAIF, SYSREG_ELR_EL1, SYSREG_NZCV, SYSREG_SPSR_EL1, SYSREG_VBAR_EL1,
};

pub(super) fn emit_system(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn: Instruction,
    insn_pc: u64,
) -> Option<bool> {
    match insn {
        Instruction::B { offset } => {
            emit_exit_const(
                builder,
                ctx,
                insn_pc.wrapping_add(offset as u64),
                EXIT_BLOCK_END,
            );
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Bl { offset } => {
            let lr = iconst(builder, insn_pc.wrapping_add(4));
            store_gpr(builder, ctx.state_ptr, 30, lr);
            emit_exit_const(
                builder,
                ctx,
                insn_pc.wrapping_add(offset as u64),
                EXIT_BLOCK_END,
            );
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Br { rn } => {
            let target = load_gpr(builder, ctx.state_ptr, rn);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Blr { rn } => {
            let target = load_gpr(builder, ctx.state_ptr, rn);
            let lr = iconst(builder, insn_pc.wrapping_add(4));
            store_gpr(builder, ctx.state_ptr, 30, lr);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Ret { rn } => {
            let target = load_gpr(builder, ctx.state_ptr, rn);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::BCond { cond, offset } => {
            let taken = cond_value(builder, ctx, cond);
            let target = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let fallthrough = iconst(builder, insn_pc.wrapping_add(4));
            let next = builder.ins().select(taken, target, fallthrough);
            emit_exit_value(builder, ctx, next, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Cbz { sf, rt, offset } => {
            let value = load_gpr(builder, ctx.state_ptr, rt);
            let value = trunc(builder, value, sf);
            let zero = builder.ins().icmp_imm_s(IntCC::Equal, value, 0);
            let target = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let fallthrough = iconst(builder, insn_pc.wrapping_add(4));
            let next = builder.ins().select(zero, target, fallthrough);
            emit_exit_value(builder, ctx, next, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Cbnz { sf, rt, offset } => {
            let value = load_gpr(builder, ctx.state_ptr, rt);
            let value = trunc(builder, value, sf);
            let nonzero = builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
            let target = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let fallthrough = iconst(builder, insn_pc.wrapping_add(4));
            let next = builder.ins().select(nonzero, target, fallthrough);
            emit_exit_value(builder, ctx, next, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Adr { rd, offset } => {
            let value = iconst(builder, insn_pc.wrapping_add(offset as u64));
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::Adrp { rd, offset } => {
            let base = insn_pc & !0xFFF;
            let value = iconst(builder, base.wrapping_add(offset as u64));
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::Mrs { rt, sysreg } => {
            let value = match sysreg {
                SYSREG_NZCV => load_state(builder, ctx.state_ptr, STATE_NZCV),
                SYSREG_DAIF => load_state(builder, ctx.state_ptr, STATE_DAIF),
                SYSREG_VBAR_EL1 => load_state(builder, ctx.state_ptr, STATE_VBAR),
                SYSREG_ELR_EL1 => load_state(builder, ctx.state_ptr, STATE_ELR),
                SYSREG_SPSR_EL1 => load_state(builder, ctx.state_ptr, STATE_SPSR),
                _ => return Some(false),
            };
            store_gpr(builder, ctx.state_ptr, rt, value);
        }
        Instruction::Msr { rt, sysreg } => {
            let value = load_gpr(builder, ctx.state_ptr, rt);
            match sysreg {
                SYSREG_NZCV => {
                    let value = builder.ins().band_imm_s(value, 0xF000_0000);
                    store_state(builder, ctx.state_ptr, STATE_NZCV, value);
                }
                SYSREG_DAIF => {
                    let value = builder.ins().band_imm_s(value, 0x3C0);
                    store_state(builder, ctx.state_ptr, STATE_DAIF, value);
                }
                SYSREG_VBAR_EL1 => {
                    // The bottom 11 bits are RES0; match the interpreter's
                    // VBAR_EL1 WARL mask.
                    let mask = iconst(builder, !0x7FFu64);
                    let value = builder.ins().band(value, mask);
                    store_state(builder, ctx.state_ptr, STATE_VBAR, value);
                }
                SYSREG_ELR_EL1 => store_state(builder, ctx.state_ptr, STATE_ELR, value),
                SYSREG_SPSR_EL1 => store_state(builder, ctx.state_ptr, STATE_SPSR, value),
                _ => return Some(false),
            }
        }
        Instruction::Eret => {
            let target = load_state(builder, ctx.state_ptr, STATE_ELR);
            let spsr = load_state(builder, ctx.state_ptr, STATE_SPSR);
            // Match the interpreter: a reserved SPSR mode is an undefined
            // instruction trap rather than a PSTATE update.
            let mode = builder.ins().band_imm_s(spsr, 0xF);
            let is_el0 = builder.ins().icmp_imm_s(IntCC::Equal, mode, 0);
            let is_el1t = builder.ins().icmp_imm_s(IntCC::Equal, mode, 4);
            let is_el1h = builder.ins().icmp_imm_s(IntCC::Equal, mode, 5);
            let ok01 = builder.ins().bor(is_el0, is_el1t);
            let mode_ok = builder.ins().bor(ok01, is_el1h);
            let valid_block = builder.create_block();
            let invalid_block = builder.create_block();
            builder
                .ins()
                .brif(mode_ok, valid_block, &[], invalid_block, &[]);
            builder.switch_to_block(invalid_block);
            builder.seal_block(invalid_block);
            emit_exit_const(builder, ctx, insn_pc, EXIT_UNDEFINED);
            builder.ins().jump(ctx.exit_block, &[]);
            builder.switch_to_block(valid_block);
            builder.seal_block(valid_block);
            let nzcv = builder.ins().band_imm_s(spsr, 0xF000_0000);
            store_state(builder, ctx.state_ptr, STATE_NZCV, nzcv);
            let daif = builder.ins().band_imm_s(spsr, 0x3C0);
            store_state(builder, ctx.state_ptr, STATE_DAIF, daif);
            let eret_flag = iconst(builder, 1);
            store_state(builder, ctx.state_ptr, STATE_ERET_FLAG, eret_flag);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Wfi => {
            emit_exit_const(builder, ctx, insn_pc.wrapping_add(4), EXIT_WFI);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        Instruction::Nop => {}
        Instruction::Svc { .. } => {
            emit_exit_const(builder, ctx, insn_pc, EXIT_SVC);
            builder.ins().jump(ctx.exit_block, &[]);
            return Some(true);
        }
        _ => return None,
    }
    Some(false)
}
