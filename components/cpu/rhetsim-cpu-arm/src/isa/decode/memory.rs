//! Load/store, exclusive, atomic, and cache-related decoding.
use super::*;

pub(super) fn decode_exclusive_atomics(insn: u32) -> Option<Instruction> {
    // ═══ LSE atomics and LDAPR ════════════════════════════════
    // CAS/CASA/CASL/CASAL: size 001000 A R 1 Rs 11111 Rn Rt
    if (insn & 0x3FA0_7C00) == 0x08A0_7C00 {
        let size_code = (insn >> 30) & 3;
        return Some(Instruction::Cas {
            size: 1u8 << size_code,
            acquire: (insn >> 22) & 1 != 0,
            release: (insn >> 15) & 1 != 0,
            rs: rm(insn),
            rt: rd(insn),
            rn: rn(insn),
        });
    }
    // LDAPR: size 111000 1 0 11111 1 1 00000 Rn Rt
    if (insn & 0x3FFF_FC00) == 0x38BF_C000 {
        let size_code = (insn >> 30) & 3;
        return Some(Instruction::Ldapr {
            size: 1u8 << size_code,
            rt: rd(insn),
            rn: rn(insn),
        });
    }
    // Atomic memory operations (LDADD/LDCLR/LDEOR/LDSET/LDSMAX/LDSMIN/
    // LDUMAX/LDUMIN/SWP and acquire/release forms). STADD is Rt=31.
    if (insn >> 24) & 0x3F == 0b111000 && (insn >> 21) & 1 == 1 && (insn & 0x0C00) == 0 {
        let opc = (insn >> 12) & 0xF;
        let op = match opc {
            0 => Some(AtomicOp::Add),
            1 => Some(AtomicOp::Clr),
            2 => Some(AtomicOp::Eor),
            3 => Some(AtomicOp::Set),
            4 => Some(AtomicOp::SMax),
            5 => Some(AtomicOp::SMin),
            6 => Some(AtomicOp::UMax),
            7 => Some(AtomicOp::UMin),
            8 => Some(AtomicOp::Swap),
            _ => None,
        };
        if let Some(op) = op {
            let size_code = (insn >> 30) & 3;
            return Some(Instruction::Atomic {
                size: 1u8 << size_code,
                acquire: (insn >> 23) & 1 != 0,
                release: (insn >> 22) & 1 != 0,
                rs: rm(insn),
                op,
                rn: rn(insn),
                rt: rd(insn),
            });
        }
    }

    // ═══ Load/store exclusive and acquire/release ══════════════
    if (insn >> 24) & 0x3F == 0b001000 {
        let size_code = (insn >> 30) & 0x3;
        let size = 1u8 << size_code;
        let o2 = (insn >> 23) & 1;
        let l = (insn >> 22) & 1;
        let o1 = (insn >> 21) & 1;
        let rs = ((insn >> 16) & 0x1F) as u8;
        let o0 = (insn >> 15) & 1;
        let rt2_val = ((insn >> 10) & 0x1F) as u8;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        if o1 == 0 && rt2_val == 31 && o2 == 0 {
            if l == 1 {
                if rs == 31 {
                    return Some(Instruction::Ldxr {
                        size,
                        rt: rt_val,
                        rn: rn_val,
                        acquire: o0 != 0,
                    });
                }
            } else {
                return Some(Instruction::Stxr {
                    size,
                    rs,
                    rt: rt_val,
                    rn: rn_val,
                    release: o0 != 0,
                });
            }
        } else if o1 == 0 && rt2_val == 31 && o2 == 1 && o0 == 1 && rs == 31 {
            return Some(if l == 1 {
                Instruction::Ldar {
                    size,
                    rt: rt_val,
                    rn: rn_val,
                }
            } else {
                Instruction::Stlr {
                    size,
                    rt: rt_val,
                    rn: rn_val,
                }
            });
        }
    }
    None
}

pub(super) fn decode_load_store(insn: u32) -> Option<Instruction> {
    // ═══ Loads and stores ═════════════════════════════════════

    // LDR (literal): opc 011 V=0 00 imm19 Rt  (bits[29:24] = 011000)
    if (insn >> 24) & 0x3F == 0b011000 {
        let opc30 = (insn >> 30) & 3;
        let imm19 = (insn >> 5) & 0x7FFFF;
        let rt_val = rd(insn);
        return Some(match opc30 {
            0 => Instruction::LdrLit {
                sf: false,
                rt: rt_val,
                offset: sign_extend(imm19 << 2, 21),
            },
            1 => Instruction::LdrLit {
                sf: true,
                rt: rt_val,
                offset: sign_extend(imm19 << 2, 21),
            },
            _ => Instruction::Unknown(insn),
        });
    }

    // LDP/STP (SIMD&FP): opc V=1 101 type L imm7 Rt2 Rn Rt
    if (insn >> 27) & 0x7 == 0b101 && (insn >> 26) & 1 == 1 && (insn >> 25) & 1 == 0 {
        let opc = (insn >> 30) & 3;
        let bytes = match opc {
            0 => 4u8,
            1 => 8u8,
            2 => 16u8,
            _ => return Some(Instruction::Unknown(insn)),
        };
        let type_field = (insn >> 23) & 0x7;
        let wb = match type_field {
            0b000 | 0b010 => WriteBack::None,
            0b001 => WriteBack::Post,
            0b011 => WriteBack::Pre,
            _ => return Some(Instruction::Unknown(insn)),
        };
        let l = (insn >> 22) & 1;
        let imm7 = (insn >> 15) & 0x7F;
        let offset = sign_extend(imm7, 7) * i64::from(bytes);
        let rt_val = rd(insn);
        let rt2_val = rt2(insn);
        let rn_val = rn(insn);
        return Some(if l == 1 {
            Instruction::FpLdp {
                bytes,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            }
        } else {
            Instruction::FpStp {
                bytes,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            }
        });
    }

    // LDP/STP: opc V=0 101 type L imm7 Rt2 Rn Rt  (bits[29:27]=101, bit[26]=0, bit[25]=0)
    if (insn >> 27) & 0x7 == 0b101 && (insn >> 26) & 1 == 0 && (insn >> 25) & 1 == 0 {
        let is_sf = sf(insn);
        let type_field = (insn >> 23) & 0x7;
        let l = (insn >> 22) & 1;
        let imm7 = (insn >> 15) & 0x7F;
        let scale: i64 = if is_sf { 8 } else { 4 };
        let offset = sign_extend(imm7, 7) * scale;
        let rt2_val = rt2(insn);
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let wb = match type_field {
            0b000 | 0b010 => WriteBack::None,
            0b001 => WriteBack::Post,
            0b011 => WriteBack::Pre,
            _ => return Some(Instruction::Unknown(insn)),
        };
        if l == 1 {
            return Some(Instruction::Ldp {
                sf: is_sf,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            });
        } else {
            return Some(Instruction::Stp {
                sf: is_sf,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            });
        }
    }

    // LDR/STR (unsigned offset, SIMD&FP): size 111 V=1 01 opc imm12 Rn Rt
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 1 && (insn >> 24) & 0x3 == 0b01 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm12 = ((insn >> 10) & 0xFFF) as i64;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let bytes = match (size, opc) {
            (0, 2) | (0, 3) => 16,
            (1, 0) | (1, 1) => 2,
            (2, 0) | (2, 1) => 4,
            (3, 0) | (3, 1) => 8,
            _ => 0,
        };
        if bytes != 0 {
            let is_load = opc & 1 != 0;
            let offset = imm12 * i64::from(bytes);
            return Some(if is_load {
                Instruction::FpLdr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb: WriteBack::None,
                }
            } else {
                Instruction::FpStr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb: WriteBack::None,
                }
            });
        }
    }

    // LDR/STR (unsigned offset): size 111 V=0 01 opc imm12 Rn Rt
    // bits[29:27]=111, bit[26]=0, bits[25:24]=01
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 0 && (insn >> 24) & 0x3 == 0b01 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm12 = ((insn >> 10) & 0xFFF) as i64;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        match (size, opc) {
            (3, 0) => {
                return Some(Instruction::StrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 8,
                    wb: WriteBack::None,
                })
            }
            (3, 1) => {
                return Some(Instruction::LdrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 8,
                    wb: WriteBack::None,
                })
            }
            (2, 0) => {
                return Some(Instruction::StrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 4,
                    wb: WriteBack::None,
                })
            }
            (2, 1) => {
                return Some(Instruction::LdrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 4,
                    wb: WriteBack::None,
                })
            }
            (0, 0) => {
                return Some(Instruction::StrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12,
                    wb: WriteBack::None,
                })
            }
            (0, 1) => {
                return Some(Instruction::LdrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12,
                    wb: WriteBack::None,
                })
            }
            (1, 0) => {
                return Some(Instruction::StrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 2,
                    wb: WriteBack::None,
                })
            }
            (1, 1) => {
                return Some(Instruction::LdrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 2,
                    wb: WriteBack::None,
                })
            }
            (2, 2) => {
                return Some(Instruction::LdrswImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 4,
                    wb: WriteBack::None,
                })
            }
            (0, 2) | (0, 3) => {
                return Some(Instruction::LdrsbImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12,
                    wb: WriteBack::None,
                })
            }
            (1, 2) | (1, 3) => {
                return Some(Instruction::LdrshImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 2,
                    wb: WriteBack::None,
                })
            }
            (3, 2) => return Some(Instruction::Nop), // PRFM unsigned offset
            _ => {}
        }
    }

    // LDR/STR (register offset): size 111 V=0 00 opc 1 Rm option S 10 Rn Rt
    if (insn >> 27) & 0x7 == 0b111
        && (insn >> 26) & 1 == 0
        && (insn >> 24) & 0x3 == 0b00
        && (insn >> 21) & 1 == 1
        && (insn >> 10) & 0x3 == 0b10
    {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        if size == 3 && opc == 2 {
            return Some(Instruction::Nop); // PRFM register offset
        }
        let Some(kind) = load_store_kind(size, opc) else {
            return Some(Instruction::Unknown(insn));
        };
        let option = (insn >> 13) & 7;
        let Some(extend) = decode_extend(option) else {
            return Some(Instruction::Unknown(insn));
        };
        let shift = if (insn >> 12) & 1 != 0 {
            load_store_scale_bits(kind)
        } else {
            0
        };
        return Some(Instruction::LoadStoreReg {
            kind,
            rt: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
            extend,
            shift,
        });
    }

    // LDR/STR (pre/post-index, SIMD&FP): size 111 V=1 00 opc imm9 wb Rn Rt
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 1 && (insn >> 24) & 0x3 == 0b00 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm9 = (insn >> 12) & 0x1FF;
        let wb_type = (insn >> 10) & 3;
        let wb = match wb_type {
            0b00 | 0b10 => WriteBack::None,
            0b01 => WriteBack::Post,
            0b11 => WriteBack::Pre,
            _ => return Some(Instruction::Unknown(insn)),
        };
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let offset = sign_extend(imm9, 9);
        let bytes = match (size, opc) {
            (0, 2) | (0, 3) => 16,
            (1, 0) | (1, 1) => 2,
            (2, 0) | (2, 1) => 4,
            (3, 0) | (3, 1) => 8,
            _ => 0,
        };
        if bytes != 0 {
            return Some(if opc & 1 != 0 {
                Instruction::FpLdr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            } else {
                Instruction::FpStr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            });
        }
    }

    // LDR/STR (pre/post-index): size 111 V=0 00 opc imm9 wb Rn Rt
    // bits[29:27]=111, bit[26]=0, bits[25:24]=00
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 0 && (insn >> 24) & 0x3 == 0b00 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm9 = (insn >> 12) & 0x1FF;
        let wb_type = (insn >> 10) & 3;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let offset = sign_extend(imm9, 9);
        let wb = match wb_type {
            0b00 | 0b10 => WriteBack::None,
            0b01 => WriteBack::Post,
            0b11 => WriteBack::Pre,
            _ => return Some(Instruction::Unknown(insn)),
        };
        match (size, opc) {
            (3, 0) => {
                return Some(Instruction::StrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (3, 1) => {
                return Some(Instruction::LdrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (2, 0) => {
                return Some(Instruction::StrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (2, 1) => {
                return Some(Instruction::LdrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (0, 0) => {
                return Some(Instruction::StrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (0, 1) => {
                return Some(Instruction::LdrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (1, 0) => {
                return Some(Instruction::StrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (1, 1) => {
                return Some(Instruction::LdrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (2, 2) => {
                return Some(Instruction::LdrswImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (0, 2) | (0, 3) => {
                return Some(Instruction::LdrsbImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (1, 2) | (1, 3) => {
                return Some(Instruction::LdrshImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                })
            }
            (3, 2) => return Some(Instruction::Nop), // PRFUM
            _ => {}
        }
    }
    None
}
