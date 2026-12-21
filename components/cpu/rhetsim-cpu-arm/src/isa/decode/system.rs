//! Branch, system, and address-generation decoding.
use super::*;

pub(super) fn decode_branches(insn: u32) -> Option<Instruction> {
    // ═══ Branches ═════════════════════════════════════════════
    // B: 000101 imm26
    if insn >> 26 == 0b000101 {
        let imm26 = insn & 0x03FF_FFFF;
        return Some(Instruction::B {
            offset: sign_extend(imm26 << 2, 28),
        });
    }
    // BL: 100101 imm26
    if insn >> 26 == 0b100101 {
        let imm26 = insn & 0x03FF_FFFF;
        return Some(Instruction::Bl {
            offset: sign_extend(imm26 << 2, 28),
        });
    }
    // B.cond: 01010100 imm19 0 cond
    if (insn >> 24) & 0xFF == 0x54 {
        let imm19 = (insn >> 5) & 0x7FFFF;
        let cond = decode_cond(insn & 0xF);
        return Some(Instruction::BCond {
            cond,
            offset: sign_extend(imm19 << 2, 21),
        });
    }
    // CBZ/CBNZ: sf 011010 op imm19 Rt  (bits[30:25] = 011010)
    if (insn >> 25) & 0x3F == 0b011010 {
        let is_sf = sf(insn);
        let op = (insn >> 24) & 1;
        let imm19 = (insn >> 5) & 0x7FFFF;
        let rt = rd(insn);
        let offset = sign_extend(imm19 << 2, 21);
        return Some(if op == 0 {
            Instruction::Cbz {
                sf: is_sf,
                rt,
                offset,
            }
        } else {
            Instruction::Cbnz {
                sf: is_sf,
                rt,
                offset,
            }
        });
    }
    // TBZ/TBNZ: b5 011011 op b40 imm14 Rt
    if (insn >> 25) & 0x3F == 0b011011 {
        let is_64 = (insn >> 31) & 1 != 0;
        let bit = (((insn >> 31) & 1) << 5) | ((insn >> 19) & 0x1F);
        let imm14 = (insn >> 5) & 0x3FFF;
        return Some(Instruction::TestBranch {
            is_64,
            nz: (insn >> 24) & 1 != 0,
            bit: bit as u8,
            rt: rd(insn),
            offset: sign_extend(imm14 << 2, 16),
        });
    }

    // BR/BLR/RET: 1101011 opc 11111 000000 Rn 00000
    if (insn >> 25) == 0b1101011
        && (insn >> 16) & 0x1F == 0b11111
        && (insn >> 10) & 0x3F == 0
        && insn & 0x1F == 0
    {
        let opc = (insn >> 21) & 0xF;
        let rn_val = rn(insn);
        return Some(match opc {
            0b0000 => Instruction::Br { rn: rn_val },
            0b0001 => Instruction::Blr { rn: rn_val },
            0b0010 => Instruction::Ret { rn: rn_val },
            0b0100 => Instruction::Eret,
            _ => Instruction::Unknown(insn),
        });
    }
    None
}

pub(super) fn decode_system(insn: u32) -> Option<Instruction> {
    // ═══ System instructions ══════════════════════════════════
    if insn == 0xD503201F {
        return Some(Instruction::Nop);
    }
    // WFI waits for an interrupt (modeled as real wait state). WFE waits for
    // an event; without a modeled event register it is a hint/no-op so
    // spin-table holding-pen loops keep polling memory.
    if insn == 0xD503207F {
        return Some(Instruction::Wfi);
    }
    if insn == 0xD503205F {
        return Some(Instruction::Nop);
    }
    if insn == 0xD503209F || insn == 0xD50320BF {
        return Some(Instruction::Nop);
    }
    // HINT space (BTI, CSDB, PAC/AUT hints, etc.): architectural no-ops when
    // the corresponding optional feature is absent.
    if (insn & 0xFFFF_F01F) == 0xD503_201F {
        return Some(Instruction::Nop);
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_309F {
        return Some(Instruction::Barrier {
            kind: BarrierKind::Dsb,
        });
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_30BF {
        return Some(Instruction::Barrier {
            kind: BarrierKind::Dmb,
        });
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_30DF {
        return Some(Instruction::Barrier {
            kind: BarrierKind::Isb,
        });
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_305F {
        return Some(Instruction::Clrex);
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_40DF {
        return Some(Instruction::DaifSet {
            imm: ((insn >> 8) & 0xF) as u8,
        });
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_40FF {
        return Some(Instruction::DaifClr {
            imm: ((insn >> 8) & 0xF) as u8,
        });
    }
    // BRK #imm16: 11010100 001 imm16 000 00
    if (insn & 0xFFE0_001F) == 0xD420_0000 {
        let imm16 = ((insn >> 5) & 0xFFFF) as u16;
        return Some(Instruction::Brk { imm: imm16 });
    }
    // SYS (TLBI/DC/IC): 1101010100 0 00 001 ...
    if (insn & 0xFFF8_0000) == 0xD508_0000 {
        let op1 = (insn >> 16) & 7;
        let crn = (insn >> 12) & 0xF;
        if op1 == 0 && crn == 8 {
            let crm = ((insn >> 8) & 0xF) as u8;
            let op2 = ((insn >> 5) & 0x7) as u8;
            let rt = (insn & 0x1F) as u8;
            return Some(Instruction::Tlbi { crm, op2, rt });
        }
        if crn == 7 {
            let crm = ((insn >> 8) & 0xF) as u8;
            let op2 = ((insn >> 5) & 0x7) as u8;
            let rt = (insn & 0x1F) as u8;
            return Some(Instruction::CacheOp {
                op1: op1 as u8,
                crm,
                op2,
                rt,
            });
        }
    }
    // SVC: 11010100_000 imm16 000 01
    if insn >> 21 == 0b110_1010_0000 && (insn & 0x1F) == 1 {
        let imm16 = ((insn >> 5) & 0xFFFF) as u16;
        return Some(Instruction::Svc { imm: imm16 });
    }
    // MRS: 1101010100 1 ...
    if (insn >> 20) & 0xFFF == 0xD53 {
        let sysreg = ((insn >> 5) & 0xFFFF) as u16;
        return Some(Instruction::Mrs {
            rt: rd(insn),
            sysreg,
        });
    }
    // MSR: 1101010100 0 ...
    if (insn >> 20) & 0xFFF == 0xD51 {
        let sysreg = ((insn >> 5) & 0xFFFF) as u16;
        return Some(Instruction::Msr {
            rt: rd(insn),
            sysreg,
        });
    }
    None
}

pub(super) fn decode_address(insn: u32) -> Option<Instruction> {
    // ═══ ADR/ADRP ═════════════════════════════════════════════
    if (insn >> 24) & 0x1F == 0b10000 {
        let op = (insn >> 31) & 1;
        let immlo = (insn >> 29) & 3;
        let immhi = (insn >> 5) & 0x7FFFF;
        let imm = (immhi << 2) | immlo;
        let rd_val = rd(insn);
        if op == 0 {
            return Some(Instruction::Adr {
                rd: rd_val,
                offset: sign_extend(imm, 21),
            });
        } else {
            return Some(Instruction::Adrp {
                rd: rd_val,
                offset: sign_extend(imm, 21) << 12,
            });
        }
    }
    None
}
