//! Lowered RISC-V instruction emission dispatch.

use super::*;

pub(crate) fn emit_instruction(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    emit: EmitInsn<'_>,
) -> Option<()> {
    let EmitInsn {
        insn,
        insn_pc,
        insn_size,
        idx,
        raw,
        smp,
    } = emit;
    let exit_block = ctx.exit_block;
    match insn {
        Instruction::Lui { rd, imm } => {
            if *rd != 0 {
                let val = builder.ins().iconst(I64, *imm);
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::Auipc { rd, imm } => {
            if *rd != 0 {
                let result = insn_pc.wrapping_add(*imm as u64);
                let val = builder.ins().iconst(I64, result as i64);
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::OpImm {
            funct3,
            rd,
            rs1,
            imm,
            funct7,
        } => {
            if *rd != 0 {
                let src = load_reg(builder, ctx, *rs1);
                let shamt = (*imm as u64) & 0x3F;
                let val = match funct3 {
                    0 => {
                        let iv = builder.ins().iconst(I64, *imm);
                        builder.ins().iadd(src, iv)
                    }
                    1 => {
                        let sh = builder.ins().iconst(I64, shamt as i64);
                        builder.ins().ishl(src, sh)
                    }
                    2 => {
                        let iv = builder.ins().iconst(I64, *imm);
                        let cmp = builder.ins().icmp(IntCC::SignedLessThan, src, iv);
                        builder.ins().uextend(I64, cmp)
                    }
                    3 => {
                        let iv = builder.ins().iconst(I64, *imm);
                        let cmp = builder.ins().icmp(IntCC::UnsignedLessThan, src, iv);
                        builder.ins().uextend(I64, cmp)
                    }
                    4 => {
                        let iv = builder.ins().iconst(I64, *imm);
                        builder.ins().bxor(src, iv)
                    }
                    5 => {
                        let sh = builder.ins().iconst(I64, shamt as i64);
                        if funct7 & 0x20 != 0 {
                            builder.ins().sshr(src, sh)
                        } else {
                            builder.ins().ushr(src, sh)
                        }
                    }
                    6 => {
                        let iv = builder.ins().iconst(I64, *imm);
                        builder.ins().bor(src, iv)
                    }
                    7 => {
                        let iv = builder.ins().iconst(I64, *imm);
                        builder.ins().band(src, iv)
                    }
                    _ => src,
                };
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::Op {
            funct3,
            funct7,
            rd,
            rs1,
            rs2,
        } => {
            if *rd != 0 {
                let a = load_reg(builder, ctx, *rs1);
                let b = load_reg(builder, ctx, *rs2);
                let val = if *funct7 == 0x01 {
                    emit_m_op(builder, *funct3, a, b)
                } else {
                    match (funct3, funct7) {
                        (0, 0x00) => builder.ins().iadd(a, b),
                        (0, 0x20) => builder.ins().isub(a, b),
                        (1, 0x00) => {
                            let mask = builder.ins().iconst(I64, 0x3F);
                            let sh = builder.ins().band(b, mask);
                            builder.ins().ishl(a, sh)
                        }
                        (2, 0x00) => {
                            let cmp = builder.ins().icmp(IntCC::SignedLessThan, a, b);
                            builder.ins().uextend(I64, cmp)
                        }
                        (3, 0x00) => {
                            let cmp = builder.ins().icmp(IntCC::UnsignedLessThan, a, b);
                            builder.ins().uextend(I64, cmp)
                        }
                        (4, 0x00) => builder.ins().bxor(a, b),
                        (5, 0x00) => {
                            let mask = builder.ins().iconst(I64, 0x3F);
                            let sh = builder.ins().band(b, mask);
                            builder.ins().ushr(a, sh)
                        }
                        (5, 0x20) => {
                            let mask = builder.ins().iconst(I64, 0x3F);
                            let sh = builder.ins().band(b, mask);
                            builder.ins().sshr(a, sh)
                        }
                        (6, 0x00) => builder.ins().bor(a, b),
                        (7, 0x00) => builder.ins().band(a, b),
                        _ => a,
                    }
                };
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::OpImm32 {
            funct3,
            rd,
            rs1,
            imm,
            funct7,
        } => {
            if *rd != 0 {
                let src64 = load_reg(builder, ctx, *rs1);
                let src = builder.ins().ireduce(I32, src64);
                let shamt = (*imm as u32) & 0x1F;
                let val32 = match funct3 {
                    0 => {
                        let iv = builder.ins().iconst(I64, *imm as i32 as i64);
                        let iv32 = builder.ins().ireduce(I32, iv);
                        builder.ins().iadd(src, iv32)
                    }
                    1 => {
                        let sh = builder.ins().iconst(I64, shamt as i64);
                        let sh32 = builder.ins().ireduce(I32, sh);
                        builder.ins().ishl(src, sh32)
                    }
                    5 => {
                        let sh = builder.ins().iconst(I64, shamt as i64);
                        let sh32 = builder.ins().ireduce(I32, sh);
                        if funct7 & 0x20 != 0 {
                            builder.ins().sshr(src, sh32)
                        } else {
                            builder.ins().ushr(src, sh32)
                        }
                    }
                    _ => src,
                };
                let val = builder.ins().sextend(I64, val32);
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::Op32 {
            funct3,
            funct7,
            rd,
            rs1,
            rs2,
        } => {
            if *rd != 0 {
                let a64 = load_reg(builder, ctx, *rs1);
                let b64 = load_reg(builder, ctx, *rs2);
                let a = builder.ins().ireduce(I32, a64);
                let b = builder.ins().ireduce(I32, b64);
                let val32 = if *funct7 == 0x01 {
                    emit_m32_op(builder, *funct3, a, b)
                } else {
                    match (funct3, funct7) {
                        (0, 0x00) => builder.ins().iadd(a, b),
                        (0, 0x20) => builder.ins().isub(a, b),
                        (1, 0x00) => {
                            let mask = builder.ins().iconst(I64, 0x1F);
                            let m32 = builder.ins().ireduce(I32, mask);
                            let sh = builder.ins().band(b, m32);
                            builder.ins().ishl(a, sh)
                        }
                        (5, 0x00) => {
                            let mask = builder.ins().iconst(I64, 0x1F);
                            let m32 = builder.ins().ireduce(I32, mask);
                            let sh = builder.ins().band(b, m32);
                            builder.ins().ushr(a, sh)
                        }
                        (5, 0x20) => {
                            let mask = builder.ins().iconst(I64, 0x1F);
                            let m32 = builder.ins().ireduce(I32, mask);
                            let sh = builder.ins().band(b, m32);
                            builder.ins().sshr(a, sh)
                        }
                        _ => a,
                    }
                };
                let val = builder.ins().sextend(I64, val32);
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::Load {
            funct3,
            rd,
            rs1,
            offset,
        } => {
            let base = load_reg(builder, ctx, *rs1);
            let off_val = builder.ins().iconst(I64, *offset);
            let va = builder.ins().iadd(base, off_val);
            let size_val = match funct3 {
                0 | 4 => 1i64,
                1 | 5 => 2,
                2 | 6 => 4,
                3 => 8,
                _ => 1,
            };
            let raw_val = emit_guest_load(builder, ctx, va, size_val, insn_pc, idx + 1);
            if *rd != 0 {
                let val = match funct3 {
                    0 => {
                        let v = builder.ins().ireduce(I8, raw_val);
                        builder.ins().sextend(I64, v)
                    }
                    1 => {
                        let v = builder.ins().ireduce(I16, raw_val);
                        builder.ins().sextend(I64, v)
                    }
                    2 => {
                        let v = builder.ins().ireduce(I32, raw_val);
                        builder.ins().sextend(I64, v)
                    }
                    3 => raw_val,
                    4 => {
                        let m = builder.ins().iconst(I64, 0xFF);
                        builder.ins().band(raw_val, m)
                    }
                    5 => {
                        let m = builder.ins().iconst(I64, 0xFFFF);
                        builder.ins().band(raw_val, m)
                    }
                    6 => {
                        let m = builder.ins().iconst(I64, 0xFFFF_FFFFi64);
                        builder.ins().band(raw_val, m)
                    }
                    _ => raw_val,
                };
                store_rd(builder, ctx, *rd, val);
            }
        }

        Instruction::Store {
            funct3,
            rs1,
            rs2,
            offset,
        } => {
            let base = load_reg(builder, ctx, *rs1);
            let off_val = builder.ins().iconst(I64, *offset);
            let va = builder.ins().iadd(base, off_val);
            let val = load_reg(builder, ctx, *rs2);
            let size_val = match funct3 {
                0 => 1i64,
                1 => 2,
                2 => 4,
                3 => 8,
                _ => 1,
            };
            emit_guest_store(builder, ctx, va, size_val, val, insn_pc, idx + 1);
        }

        Instruction::Jal { rd, offset } => {
            if *rd != 0 {
                let link = builder.ins().iconst(I64, (insn_pc + insn_size) as i64);
                store_rd(builder, ctx, *rd, link);
            }
            let target = insn_pc.wrapping_add(*offset as u64);
            if let Some(base) = ctx.chain_slot_base {
                emit_chain_exit_with_pc(builder, ctx, target, idx + 1, base);
            } else {
                emit_exit_with_pc(builder, ctx, target, EXIT_BLOCK_END, idx + 1);
                builder.ins().jump(exit_block, &[]);
            }
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }

        Instruction::Jalr { rd, rs1, offset } => {
            let base = load_reg(builder, ctx, *rs1);
            if *rd != 0 {
                let link = builder.ins().iconst(I64, (insn_pc + insn_size) as i64);
                store_rd(builder, ctx, *rd, link);
            }
            let off_val = builder.ins().iconst(I64, *offset);
            let target = builder.ins().iadd(base, off_val);
            let mask = builder.ins().iconst(I64, !1i64);
            let target = builder.ins().band(target, mask);
            if let Some(base) = ctx.chain_slot_base {
                emit_indirect_chain_exit(builder, ctx, target, idx + 1, base);
            } else {
                emit_exit_with_pc_value(builder, ctx, target, EXIT_BLOCK_END, idx + 1);
                builder.ins().jump(exit_block, &[]);
            }
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }

        Instruction::Branch {
            funct3,
            rs1,
            rs2,
            offset,
        } => {
            let a = load_reg(builder, ctx, *rs1);
            let b = load_reg(builder, ctx, *rs2);
            let cc = match funct3 {
                0 => IntCC::Equal,
                1 => IntCC::NotEqual,
                4 => IntCC::SignedLessThan,
                5 => IntCC::SignedGreaterThanOrEqual,
                6 => IntCC::UnsignedLessThan,
                7 => IntCC::UnsignedGreaterThanOrEqual,
                _ => IntCC::Equal,
            };
            let cond = builder.ins().icmp(cc, a, b);
            let taken_block = builder.create_block();
            let not_taken_block = builder.create_block();
            builder
                .ins()
                .brif(cond, taken_block, &[], not_taken_block, &[]);

            builder.switch_to_block(taken_block);
            builder.seal_block(taken_block);
            let target = insn_pc.wrapping_add(*offset as u64);
            if let Some(base) = ctx.chain_slot_base {
                emit_chain_exit_with_pc(builder, ctx, target, idx + 1, base);
            } else {
                emit_exit_with_pc(builder, ctx, target, EXIT_BLOCK_END, idx + 1);
                builder.ins().jump(exit_block, &[]);
            }

            builder.switch_to_block(not_taken_block);
            builder.seal_block(not_taken_block);
            if let Some(base) = ctx.chain_slot_base {
                emit_chain_exit_with_pc(builder, ctx, insn_pc + insn_size, idx + 1, base + 1);
            } else {
                emit_exit_with_pc(builder, ctx, insn_pc + insn_size, EXIT_BLOCK_END, idx + 1);
                builder.ins().jump(exit_block, &[]);
            }

            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }

        Instruction::Ecall => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_ECALL, idx + 1, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::Ebreak => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_EBREAK, idx + 1, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::Mret => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_MRET, idx, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::Sret => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_SRET, idx, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::Wfi => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_WFI, idx, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::SfenceVma { .. } => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_SFENCE, idx, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::Csr { .. } => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_CSR, idx, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::Amo {
            funct5,
            aq,
            rl,
            funct3,
            rd,
            rs1,
            rs2,
        } => {
            let va = load_reg(builder, ctx, *rs1);
            let src = load_reg(builder, ctx, *rs2);
            let encoded = ((*funct5 as u64) & 0x1F)
                | (((*funct3 as u64) & 0x7) << 5)
                | (u64::from(*aq) << 8)
                | (u64::from(*rl) << 9);
            let encoded_val = builder.ins().iconst(I64, encoded as i64);
            let call = builder.ins().call(
                ctx.amo_ref,
                &[ctx.state_ptr, ctx.mem_ctx, encoded_val, va, src],
            );
            let value = builder.inst_results(call)[0];
            let fault_ptr = builder.ins().iadd_imm_s(ctx.mem_ctx, 40);
            let fault = builder.ins().load(I64, memflags(), fault_ptr, 0);
            let zero = builder.ins().iconst(I64, 0);
            let faulted = builder.ins().icmp(IntCC::NotEqual, fault, zero);
            let fault_block = builder.create_block();
            let ok_block = builder.create_block();
            let cont_block = builder.create_block();
            builder.ins().brif(faulted, fault_block, &[], ok_block, &[]);
            builder.switch_to_block(fault_block);
            builder.seal_block(fault_block);
            emit_exit_insn(builder, ctx, insn_pc, EXIT_FAULT, idx + 1, 0);
            builder.ins().jump(exit_block, &[]);
            builder.switch_to_block(ok_block);
            builder.seal_block(ok_block);
            store_rd(builder, ctx, *rd, value);
            builder.ins().jump(cont_block, &[]);
            builder.switch_to_block(cont_block);
            builder.seal_block(cont_block);
        }
        Instruction::FenceI => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_FENCEI, idx, raw);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
        Instruction::FpLoad {
            width,
            rd,
            rs1,
            offset,
        } => emit_fp_load(
            builder,
            ctx,
            *width,
            *rd,
            *rs1,
            *offset,
            EmitPoint::new(insn_pc, idx + 1),
        ),

        Instruction::FpStore {
            width,
            rs1,
            rs2,
            offset,
        } => emit_fp_store(
            builder,
            ctx,
            *width,
            *rs1,
            *rs2,
            *offset,
            EmitPoint::new(insn_pc, idx + 1),
        ),

        Instruction::FpOp {
            funct7,
            funct3,
            rd,
            rs1,
            rs2,
        } => emit_fp_op(
            builder,
            ctx,
            EmitFpOp {
                funct7: *funct7,
                funct3: *funct3,
                rd: *rd,
                rs1: *rs1,
                rs2: *rs2,
            },
            EmitPoint::new(insn_pc, idx + 1),
        ),

        Instruction::FpFma {
            opcode,
            funct7,
            rm,
            rd,
            rs1,
            rs2,
            rs3,
        } => emit_fp_fma(
            builder,
            ctx,
            EmitFpFma {
                opcode: *opcode,
                funct7: *funct7,
                rm: *rm,
                rd: *rd,
                rs1: *rs1,
                rs2: *rs2,
                rs3: *rs3,
            },
            EmitPoint::new(insn_pc, idx + 1),
        ),

        Instruction::Bitmanip {
            opcode,
            funct7,
            funct3,
            rd,
            rs1,
            rs2,
        } => emit_bitmanip(
            builder,
            ctx,
            EmitBitmanip {
                opcode: *opcode,
                funct7: *funct7,
                funct3: *funct3,
                rd: *rd,
                rs1: *rs1,
                rs2: *rs2,
            },
            EmitPoint::new(insn_pc, idx + 1),
        ),

        Instruction::BitmanipImm {
            opcode,
            funct3,
            rd,
            rs1,
            funct12,
        } => emit_bitmanip_imm(
            builder,
            ctx,
            EmitBitmanipImm {
                opcode: *opcode,
                funct3: *funct3,
                rd: *rd,
                rs1: *rs1,
                funct12: *funct12,
            },
            EmitPoint::new(insn_pc, idx + 1),
        ),

        Instruction::Cbo { op, rs1 } => emit_cbo(builder, ctx, *op, *rs1, insn_pc, idx + 1),

        Instruction::TheadSync => { /* no architectural state */ }
        Instruction::Thead { .. } | Instruction::Vector { .. } => return None,
        Instruction::Fence => {
            if smp {
                emit_exit_insn(builder, ctx, insn_pc, EXIT_FENCE, idx, raw);
                builder.ins().jump(exit_block, &[]);
                let nb = builder.create_block();
                builder.switch_to_block(nb);
                builder.seal_block(nb);
            }
        }
        Instruction::Unknown(_) => {
            emit_exit_insn(builder, ctx, insn_pc, EXIT_TRAP, idx + 1, 0);
            builder.ins().jump(exit_block, &[]);
            let nb = builder.create_block();
            builder.switch_to_block(nb);
            builder.seal_block(nb);
        }
    }
    Some(())
}
