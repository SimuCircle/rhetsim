//! Scalar floating-point and Advanced SIMD decoding.
use super::*;

pub(super) fn decode_scalar_fp(insn: u32) -> Option<Instruction> {
    // ═══ Scalar floating-point ═══════════════════════════════
    // FMADD/FMSUB/FNMADD/FNMSUB: 00011111 ftype 0 N Rm S Ra Rn Rd
    if (insn & 0xFF80_0000) == 0x1F00_0000 {
        return Some(Instruction::FpFma {
            dp: (insn >> 22) & 1 != 0,
            negate: (insn >> 21) & 1 != 0,
            rm: rm(insn),
            subtract: (insn >> 15) & 1 != 0,
            ra: ((insn >> 10) & 0x1F) as u8,
            rn: rn(insn),
            rd: rd(insn),
        });
    }
    // 3-source / 2-source arithmetic and min/max:
    // 0 0 0 11110 ftype 0 1 0 Rm opcode 1 0 Rn Rd
    if (insn & 0xFFA0_FC00) == 0x1E20_0800
        || (insn & 0xFFA0_FC00) == 0x1E20_1800
        || (insn & 0xFFA0_FC00) == 0x1E20_2800
        || (insn & 0xFFA0_FC00) == 0x1E20_3800
        || (insn & 0xFFA0_FC00) == 0x1E20_4800
        || (insn & 0xFFA0_FC00) == 0x1E20_5800
        || (insn & 0xFFA0_FC00) == 0x1E20_6800
        || (insn & 0xFFA0_FC00) == 0x1E20_7800
        || (insn & 0xFFA0_FC00) == 0x1E20_8800
    {
        let masked = insn & 0xFFA0_FC00;
        let op = match masked {
            0x1E20_0800 => FpOp::Mul,
            0x1E20_1800 => FpOp::Div,
            0x1E20_2800 => FpOp::Add,
            0x1E20_3800 => FpOp::Sub,
            0x1E20_4800 => FpOp::Max,
            0x1E20_5800 => FpOp::Min,
            0x1E20_6800 => FpOp::MaxNm,
            0x1E20_7800 => FpOp::MinNm,
            0x1E20_8800 => FpOp::Nmul,
            _ => FpOp::Add,
        };
        return Some(Instruction::Fp3 {
            op,
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
        });
    }
    // Scalar FP 1-source: 00011110 ftype 1 opcode 10000 Rn Rd
    let fp1_masked = insn & 0xFFBF_FC00;
    let fp1 = match fp1_masked {
        0x1E20_4000 => Some((true, FpOp::Add)), // placeholder handled below
        0x1E20_C000 => Some((false, FpOp::Abs)),
        0x1E21_4000 => Some((false, FpOp::Neg)),
        0x1E21_C000 => Some((false, FpOp::Sqrt)),
        0x1E24_4000 => Some((false, FpOp::RoundN)),
        0x1E24_C000 => Some((false, FpOp::RoundP)),
        0x1E25_4000 => Some((false, FpOp::RoundM)),
        0x1E25_C000 => Some((false, FpOp::RoundZ)),
        0x1E26_4000 => Some((false, FpOp::RoundA)),
        0x1E27_C000 => Some((false, FpOp::RoundI)),
        _ => None,
    };
    if fp1_masked == 0x1E20_4000 {
        return Some(Instruction::FpMovReg {
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
        });
    }
    if let Some((_, op)) = fp1 {
        return Some(Instruction::Fp1 {
            op,
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
        });
    }
    // FMOV immediate: 00011110 ftype 0 0 1 imm8 10000 00000 Rd
    if (insn & 0xFFA0_1FE0) == 0x1E20_1000 {
        return Some(Instruction::FpMovImm {
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            imm8: ((insn >> 13) & 0xFF) as u8,
        });
    }
    // FCVT precision conversion S<->D
    if (insn & 0xFFFF_FC00) == 0x1E62_4000 {
        return Some(Instruction::FpCvtPrecision {
            to_double: false,
            rd: rd(insn),
            rn: rn(insn),
        });
    }
    if (insn & 0xFFFF_FC00) == 0x1E22_C000 {
        return Some(Instruction::FpCvtPrecision {
            to_double: true,
            rd: rd(insn),
            rn: rn(insn),
        });
    }
    // FMOV general/FP
    let mov_gpr_mask = insn & 0xFFFF_FC00;
    match mov_gpr_mask {
        0x1E26_0000 | 0x9E66_0000 => {
            return Some(Instruction::FpMovGpr {
                dp: (insn >> 22) & 1 != 0,
                to_fp: false,
                gpr: rd(insn),
                fp: rn(insn),
            });
        }
        0x1E27_0000 | 0x9E67_0000 => {
            return Some(Instruction::FpMovGpr {
                dp: (insn >> 22) & 1 != 0,
                to_fp: true,
                gpr: rn(insn),
                fp: rd(insn),
            });
        }
        _ => {}
    }
    // FCMP / FCMPE
    if (insn & 0xFFA0_FC00) == 0x1E20_2000 {
        let to_zero = (insn >> 3) & 1 != 0;
        return Some(Instruction::FpCompare {
            dp: (insn >> 22) & 1 != 0,
            rn: rn(insn),
            rm: rm(insn),
            to_zero,
            signal: (insn >> 4) & 1 != 0,
        });
    }
    // FCSEL
    if (insn & 0xFFA0_0C00) == 0x1E20_0C00 {
        return Some(Instruction::FpCsel {
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
            cond: decode_cond((insn >> 12) & 0xF),
        });
    }
    // SCVTF / UCVTF (integer -> FP)
    let cvt_fp_mask = insn & 0x7FBF_FC00;
    if cvt_fp_mask == 0x1E22_0000 || cvt_fp_mask == 0x1E23_0000 {
        return Some(Instruction::FpCvtFp {
            dp: (insn >> 22) & 1 != 0,
            sf: sf(insn),
            unsigned: cvt_fp_mask == 0x1E23_0000,
            rd: rd(insn),
            rn: rn(insn),
        });
    }
    // FCVT* (FP -> integer)
    let cvt_int_mask = insn & 0x7FBF_FC00;
    let cvt_int_op = match cvt_int_mask {
        0x1E20_0000 => Some((FpRound::NearestEven, false)),
        0x1E21_0000 => Some((FpRound::NearestEven, true)),
        0x1E24_0000 => Some((FpRound::Away, false)),
        0x1E25_0000 => Some((FpRound::Away, true)),
        0x1E28_0000 => Some((FpRound::PlusInf, false)),
        0x1E29_0000 => Some((FpRound::PlusInf, true)),
        0x1E30_0000 => Some((FpRound::MinusInf, false)),
        0x1E31_0000 => Some((FpRound::MinusInf, true)),
        0x1E38_0000 => Some((FpRound::Zero, false)),
        0x1E39_0000 => Some((FpRound::Zero, true)),
        _ => None,
    };
    if let Some((round, unsigned)) = cvt_int_op {
        return Some(Instruction::FpCvtInt {
            dp: (insn >> 22) & 1 != 0,
            sf: sf(insn),
            unsigned,
            round,
            rd: rd(insn),
            rn: rn(insn),
        });
    }
    None
}

pub(super) fn decode_simd(insn: u32) -> Option<Instruction> {
    // ═══ Advanced SIMD ═════════════════════════════════════════

    // Vector three-same: 0 Q U 01110 size 1 Rm opcode 1 Rn Rd
    if (insn >> 31) == 0
        && (insn >> 24) & 0x1F == 0b01110
        && (insn >> 21) & 1 == 1
        && (insn >> 10) & 1 == 1
    {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let size = ((insn >> 22) & 0x3) as u8;
        let rm_val = rm(insn);
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        let opcode = (insn >> 11) & 0x1F;
        let (op, size_field) = match (opcode, u) {
            (0x10, false) => (Some(VecOp::Add), size),
            (0x10, true) => (Some(VecOp::Sub), size),
            (0x13, false) => (Some(VecOp::Mul), size),
            (0x12, false) => (Some(VecOp::Mla), size),
            (0x12, true) => (Some(VecOp::Mls), size),
            (0x19, false) => (
                Some(if size & 2 != 0 {
                    VecOp::Fmls
                } else {
                    VecOp::Fmla
                }),
                size & 1,
            ),
            (0x03, false) if size == 0 => (Some(VecOp::And), size),
            (0x03, false) if size == 2 => (Some(VecOp::Orr), size),
            (0x03, true) if size == 0 => (Some(VecOp::Eor), size),
            (0x1A, false) => (
                Some(if size & 2 != 0 {
                    VecOp::FSub
                } else {
                    VecOp::FAdd
                }),
                size & 1,
            ),
            (0x1B, true) if size & 2 == 0 => (Some(VecOp::FMul), size & 1),
            (0x1F, true) if size & 2 == 0 => (Some(VecOp::FDiv), size & 1),
            (0x1E, false) => (
                Some(if size & 2 != 0 {
                    VecOp::FMin
                } else {
                    VecOp::FMax
                }),
                size & 1,
            ),
            (0x18, false) => (
                Some(if size & 2 != 0 {
                    VecOp::FMinNm
                } else {
                    VecOp::FMaxNm
                }),
                size & 1,
            ),
            _ => (None, 0),
        };
        if let Some(op) = op {
            return Some(Instruction::VecBin {
                op,
                size: size_field,
                q,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            });
        }
    }

    // MOVI (modified immediate): 0 Q op 011110 000 imm8hi cmode 0 1 imm8lo Rd
    if (insn & 0x9FF8_0C00) == 0x0F00_0400 {
        let imm8 = ((((insn >> 16) & 0x7) << 5) | ((insn >> 5) & 0x1F)) as u8;
        return Some(Instruction::VecMovi {
            q: (insn >> 30) & 1 != 0,
            rd: rd(insn),
            imm8,
            cmode: ((insn >> 12) & 0xF) as u8,
            op: (insn >> 29) & 1 != 0,
        });
    }

    // DUP (element): copy from vector lane; DUP (general): copy from GPR.
    let dup_mask = insn & 0xBFE0_FC00;
    if dup_mask == 0x0E00_0400 || dup_mask == 0x0E00_0C00 {
        let imm5 = ((insn >> 16) & 0x1F) as u8;
        let to_gpr = dup_mask == 0x0E00_0C00;
        let q = (insn >> 30) & 1 != 0;
        if to_gpr {
            if imm5.count_ones() == 1 {
                let size = imm5.trailing_zeros() as u8;
                if size <= 3 {
                    return Some(Instruction::VecDupGeneral {
                        q,
                        rd: rd(insn),
                        rn: rn(insn),
                        size,
                    });
                }
            }
        } else if imm5 != 0 {
            let size = imm5.trailing_zeros() as u8;
            if size <= 3 {
                let lane = imm5 >> (size + 1);
                if lane < (16 >> size) {
                    return Some(Instruction::VecDupElement {
                        q,
                        rd: rd(insn),
                        rn: rn(insn),
                        size,
                        lane,
                    });
                }
            }
        }
    }

    // LD1/ST1 (single structure, no offset or post-index)
    if (insn & 0xBF20_F000) == 0x0C00_7000 {
        let q = (insn >> 30) & 1 != 0;
        let post = (insn >> 23) & 1 != 0;
        let load = (insn >> 22) & 1 != 0;
        let rm_val = ((insn >> 16) & 0x1F) as u8;
        let size = ((insn >> 10) & 3) as u8;
        let rt_val = rd(insn);
        let rn_val = rn(insn);
        return Some(if load {
            Instruction::NeonLd1 {
                q,
                rt: rt_val,
                size,
                rn: rn_val,
                post,
                post_rm: rm_val,
            }
        } else {
            Instruction::NeonSt1 {
                q,
                rt: rt_val,
                size,
                rn: rn_val,
                post,
                post_rm: rm_val,
            }
        });
    }
    None
}
