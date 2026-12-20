//! Integer data-processing, bitfield, and multiply/shift decoding.
use super::*;

pub(super) fn decode_immediate(insn: u32) -> Option<Instruction> {
    // ═══ Bitfield ═══════════════════════════════════════════
    if (insn >> 23) & 0x3F == 0b100110 {
        let opc = (insn >> 29) & 0x3;
        let op = match opc {
            0 => Some(BitfieldOp::Sbfm),
            1 => Some(BitfieldOp::Bfm),
            2 => Some(BitfieldOp::Ubfm),
            _ => None,
        };
        if let Some(op) = op {
            return Some(Instruction::Bitfield {
                sf: sf(insn),
                op,
                rd: rd(insn),
                rn: rn(insn),
                immr: ((insn >> 16) & 0x3F) as u8,
                imms: ((insn >> 10) & 0x3F) as u8,
            });
        }
    }

    // ═══ Extract register ══════════════════════════════════════
    // EXTR: sf 00 100111 N 0 Rm imm6 Rn Rd (N == sf)
    if (insn & 0x7F80_0000) == 0x1380_0000 {
        let is_sf = sf(insn);
        if ((insn >> 22) & 1) == u32::from(is_sf) {
            return Some(Instruction::Extr {
                sf: is_sf,
                rd: rd(insn),
                rn: rn(insn),
                rm: rm(insn),
                imm6: ((insn >> 10) & 0x3F) as u8,
            });
        }
    }

    // ═══ Add/subtract with carry ══════════════════════════════
    // ADC/ADCS/SBC/SBCS: sf op S 11010000 Rm 000000 Rn Rd
    if (insn & 0x1FE0_FC00) == 0x1A00_0000 {
        return Some(Instruction::AddCarry {
            sf: sf(insn),
            sub: (insn >> 30) & 1 != 0,
            set_flags: (insn >> 29) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
        });
    }

    // ═══ Data processing — immediate (bits[28:26] = 100) ═════
    if (insn >> 26) & 0x7 == 0b100 {
        // Add/Sub immediate: sf op S 100010 sh imm12 Rn Rd
        if (insn >> 23) & 0x3F == 0b100010 {
            let is_sf = sf(insn);
            let op = (insn >> 30) & 1;
            let s = (insn >> 29) & 1;
            let sh = (insn >> 22) & 1;
            let imm12 = (insn >> 10) & 0xFFF;
            let rn_val = rn(insn);
            let rd_val = rd(insn);
            return Some(match (op, s) {
                (0, 0) => Instruction::AddImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                (0, 1) => Instruction::AddsImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                (1, 0) => Instruction::SubImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                (1, 1) => Instruction::SubsImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                _ => Instruction::Unknown(insn),
            });
        }
        // Move wide: sf opc 100101 hw imm16 Rd
        if (insn >> 23) & 0x3F == 0b100101 {
            let is_sf = sf(insn);
            let opc = (insn >> 29) & 0x3;
            let hw = ((insn >> 21) & 0x3) as u8;
            let imm16 = ((insn >> 5) & 0xFFFF) as u16;
            let rd_val = rd(insn);
            return Some(match opc {
                0 => Instruction::MovN {
                    sf: is_sf,
                    rd: rd_val,
                    imm: imm16,
                    hw,
                },
                2 => Instruction::MovZ {
                    sf: is_sf,
                    rd: rd_val,
                    imm: imm16,
                    hw,
                },
                3 => Instruction::MovK {
                    sf: is_sf,
                    rd: rd_val,
                    imm: imm16,
                    hw,
                },
                _ => Instruction::Unknown(insn),
            });
        }
        // Logical immediate: sf opc 100100 N immr imms Rn Rd
        if (insn >> 23) & 0x3F == 0b100100 {
            let is_sf = sf(insn);
            let opc = (insn >> 29) & 0x3;
            let n = (insn >> 22) & 1;
            let immr = (insn >> 16) & 0x3F;
            let imms = (insn >> 10) & 0x3F;
            let rn_val = rn(insn);
            let rd_val = rd(insn);
            if let Some(imm) = decode_bitmask_imm(is_sf, n, immr, imms) {
                return Some(match opc {
                    0 => Instruction::AndImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    1 => Instruction::OrrImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    2 => Instruction::EorImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    3 => Instruction::AndsImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    _ => Instruction::Unknown(insn),
                });
            }
            return Some(Instruction::Unknown(insn));
        }
    }
    None
}

pub(super) fn decode_register(insn: u32) -> Option<Instruction> {
    // ═══ Data processing — register ═══════════════════════════

    // Logical shifted register: sf opc 01010 shift N Rm imm6 Rn Rd
    if (insn >> 24) & 0x1F == 0b01010 {
        let is_sf = sf(insn);
        let opc = (insn >> 29) & 0x3;
        let sh = decode_shift((insn >> 22) & 3);
        let n = (insn >> 21) & 1;
        let rm_val = rm(insn);
        let amount = ((insn >> 10) & 0x3F) as u8;
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        return Some(match (opc, n) {
            (0, 0) => Instruction::AndReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 0) => Instruction::OrrReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (2, 0) => Instruction::EorReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (3, 0) => Instruction::AndsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (0, 1) => Instruction::BicReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 1) => Instruction::OrnReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (2, 1) => Instruction::EonReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (3, 1) => Instruction::BicsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            _ => Instruction::Unknown(insn),
        });
    }

    // Add/Sub shifted register: sf op S 01011 shift 0 Rm imm6 Rn Rd
    // Add/Sub extended register: sf op S 01011 0 01 Rm option imm3 Rn Rd
    if (insn >> 24) & 0x1F == 0b01011 {
        let is_sf = sf(insn);
        let op = (insn >> 30) & 1;
        let s = (insn >> 29) & 1;
        let rm_val = rm(insn);
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        if (insn >> 21) & 1 != 0 {
            let option = (insn >> 13) & 7;
            let Some(extend) = decode_extend(option) else {
                return Some(Instruction::Unknown(insn));
            };
            let amount = ((insn >> 10) & 7) as u8;
            return Some(match (op, s) {
                (0, 0) => Instruction::AddExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                (0, 1) => Instruction::AddsExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                (1, 0) => Instruction::SubExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                (1, 1) => Instruction::SubsExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                _ => Instruction::Unknown(insn),
            });
        }
        let sh = decode_shift((insn >> 22) & 3);
        let amount = ((insn >> 10) & 0x3F) as u8;
        return Some(match (op, s) {
            (0, 0) => Instruction::AddReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (0, 1) => Instruction::AddsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 0) => Instruction::SubReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 1) => Instruction::SubsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            _ => Instruction::Unknown(insn),
        });
    }

    // One-source data processing: sf 10 11010110 opcode 000000 Rn Rd
    if (insn >> 16) & 0x7FFF == 0x5AC0 {
        let opcode = (insn >> 10) & 0x3F;
        let op = match opcode {
            0 => Some(OneSourceOp::Rbit),
            1 => Some(OneSourceOp::Rev16),
            2 => Some(OneSourceOp::Rev32),
            3 => Some(OneSourceOp::Rev),
            4 => Some(OneSourceOp::Clz),
            5 => Some(OneSourceOp::Cls),
            _ => None,
        };
        if let Some(op) = op {
            return Some(Instruction::OneSource {
                op,
                sf: sf(insn),
                rd: rd(insn),
                rn: rn(insn),
            });
        }
    }

    // Conditional select: sf op 11010100 Rm cond 0 op2 Rn Rd
    if (insn & 0x1FE0_0000) == 0x1A80_0000 {
        return Some(Instruction::CondSelect {
            sf: sf(insn),
            op: (insn >> 30) & 1 != 0,
            op2: (insn >> 10) & 1 != 0,
            cond: decode_cond((insn >> 12) & 0xF),
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
        });
    }

    // Conditional compare: sf op 1 11010010 Rm/imm5 cond 0 imm1 Rn 0 nzcv
    if (insn & 0x3FE0_0410) == 0x3A40_0000 {
        let immediate = (insn >> 11) & 1 != 0;
        return Some(Instruction::CondCompare {
            sf: sf(insn),
            op: (insn >> 30) & 1 != 0,
            immediate,
            cond: decode_cond((insn >> 12) & 0xF),
            rn: rn(insn),
            operand: ((insn >> 16) & 0x1F) as u8,
            nzcv: (insn & 0xF) as u8,
        });
    }

    // Data processing 2-source: sf 0 S 11010110 Rm opcode Rn Rd
    if (insn >> 21) & 0xFF == 0b11010110 {
        let is_sf = sf(insn);
        let rm_val = rm(insn);
        let opcode2 = (insn >> 10) & 0x3F;
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        return Some(match opcode2 {
            0b000010 => Instruction::Udiv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b000011 => Instruction::Sdiv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001000 => Instruction::Lslv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001001 => Instruction::Lsrv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001010 => Instruction::Asrv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001011 => Instruction::Rorv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            _ => Instruction::Unknown(insn),
        });
    }

    // Data processing 3-source: sf op54 11011 op31 Rm o0 Ra Rn Rd
    if (insn >> 24) & 0x1F == 0b11011 && (insn >> 29) & 0x3 == 0 {
        let is_sf = sf(insn);
        let op31 = (insn >> 21) & 0x7;
        let o0 = (insn >> 15) & 1;
        let ra = ((insn >> 10) & 0x1F) as u8;
        let rm_val = rm(insn);
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        return Some(match (op31, o0, is_sf) {
            (0, 0, _) => Instruction::Madd {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (0, 1, _) => Instruction::Msub {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (1, 0, true) => Instruction::Smaddl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (1, 1, true) => Instruction::Smsubl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (2, 0, true) => Instruction::Smulh {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            (5, 0, true) => Instruction::Umaddl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (5, 1, true) => Instruction::Umsubl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (6, 0, true) => Instruction::Umulh {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            _ => Instruction::Unknown(insn),
        });
    }
    None
}
