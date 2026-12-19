use rhetsim_cpu_arm::frontend::decode::*;

#[test]
fn decode_add_imm() {
    // ADD X1, X2, #42
    let insn = decode(0x9100A841);
    assert_eq!(
        insn,
        Instruction::AddImm {
            sf: true,
            rd: 1,
            rn: 2,
            imm: 42,
            shift: false
        }
    );
}

#[test]
fn decode_sub_imm() {
    // SUB X1, X2, #10
    let insn = decode(0xD1002841);
    assert_eq!(
        insn,
        Instruction::SubImm {
            sf: true,
            rd: 1,
            rn: 2,
            imm: 10,
            shift: false
        }
    );
}

#[test]
fn decode_movz() {
    // MOVZ X0, #0x1234
    let insn = decode(0xD2824680);
    assert_eq!(
        insn,
        Instruction::MovZ {
            sf: true,
            rd: 0,
            imm: 0x1234,
            hw: 0
        }
    );
}

#[test]
fn decode_b() {
    // B +8
    let insn = decode(0x14000002);
    assert_eq!(insn, Instruction::B { offset: 8 });
}

#[test]
fn decode_bl() {
    // BL +16
    let insn = decode(0x94000004);
    assert_eq!(insn, Instruction::Bl { offset: 16 });
}

#[test]
fn decode_ret() {
    // RET (X30)
    let insn = decode(0xD65F03C0);
    assert_eq!(insn, Instruction::Ret { rn: 30 });
}

#[test]
fn decode_nop() {
    assert_eq!(decode(0xD503201F), Instruction::Nop);
}

#[test]
fn decode_add_reg() {
    // ADD X1, X2, X3
    let insn = decode(0x8B030041);
    assert_eq!(
        insn,
        Instruction::AddReg {
            sf: true,
            rd: 1,
            rn: 2,
            rm: 3,
            shift: ShiftType::Lsl,
            amount: 0
        }
    );
}

#[test]
fn decode_subs_reg() {
    // SUBS X1, X2, X3
    let insn = decode(0xEB030041);
    assert_eq!(
        insn,
        Instruction::SubsReg {
            sf: true,
            rd: 1,
            rn: 2,
            rm: 3,
            shift: ShiftType::Lsl,
            amount: 0
        }
    );
}

#[test]
fn decode_str_imm() {
    // STR X0, [X1]
    let insn = decode(0xF9000020);
    assert_eq!(
        insn,
        Instruction::StrImm {
            sf: true,
            rt: 0,
            rn: 1,
            offset: 0,
            wb: WriteBack::None
        }
    );
}

#[test]
fn decode_ldr_imm() {
    // LDR X0, [X1, #8]
    let insn = decode(0xF9400420);
    assert_eq!(
        insn,
        Instruction::LdrImm {
            sf: true,
            rt: 0,
            rn: 1,
            offset: 8,
            wb: WriteBack::None
        }
    );
}

#[test]
fn decode_svc() {
    // SVC #0
    let insn = decode(0xD4000001);
    assert_eq!(insn, Instruction::Svc { imm: 0 });
}

#[test]
fn decode_cbz() {
    // CBZ X0, +12
    let insn = decode(0xB4000060);
    assert_eq!(
        insn,
        Instruction::Cbz {
            sf: true,
            rt: 0,
            offset: 12
        }
    );
}

#[test]
fn decode_cbnz() {
    // CBNZ X0, -4
    let insn = decode(0xB5FFFFE0);
    assert_eq!(
        insn,
        Instruction::Cbnz {
            sf: true,
            rt: 0,
            offset: -4
        }
    );
}

#[test]
fn decode_stp() {
    // STP X0, X1, [X2]
    let insn = decode(0xA9000440);
    assert_eq!(
        insn,
        Instruction::Stp {
            sf: true,
            rt: 0,
            rt2: 1,
            rn: 2,
            offset: 0,
            wb: WriteBack::None
        }
    );
}

#[test]
fn decode_ldp() {
    // LDP X3, X4, [X2]
    let insn = decode(0xA9401043);
    assert_eq!(
        insn,
        Instruction::Ldp {
            sf: true,
            rt: 3,
            rt2: 4,
            rn: 2,
            offset: 0,
            wb: WriteBack::None
        }
    );
}

#[test]
fn decode_strb() {
    // STRB W0, [X1]
    let insn = decode(0x39000020);
    assert_eq!(
        insn,
        Instruction::StrbImm {
            rt: 0,
            rn: 1,
            offset: 0,
            wb: WriteBack::None
        }
    );
}

#[test]
fn decode_ldrb() {
    // LDRB W2, [X1]
    let insn = decode(0x39400022);
    assert_eq!(
        insn,
        Instruction::LdrbImm {
            rt: 2,
            rn: 1,
            offset: 0,
            wb: WriteBack::None
        }
    );
}

#[test]
fn decode_barriers_and_cache_hints() {
    assert_eq!(
        decode(0xD5033FBF),
        Instruction::Barrier {
            kind: BarrierKind::Dmb
        }
    );
    assert_eq!(
        decode(0xD5033F9F),
        Instruction::Barrier {
            kind: BarrierKind::Dsb
        }
    );
    assert_eq!(
        decode(0xD5033FDF),
        Instruction::Barrier {
            kind: BarrierKind::Isb
        }
    );
    assert_eq!(decode(0xD5033F5F), Instruction::Clrex);
    assert_eq!(decode(0xD503205F), Instruction::Wfi);
}

#[test]
fn decode_daif_immediate() {
    assert_eq!(decode(0xD50342DF), Instruction::DaifSet { imm: 2 });
    assert_eq!(decode(0xD50342FF), Instruction::DaifClr { imm: 2 });
    assert_eq!(decode(0xD50343DF), Instruction::DaifSet { imm: 3 });
}

#[test]
fn decode_brk_and_tlbi() {
    assert_eq!(decode(0xD4202460), Instruction::Brk { imm: 0x123 });
    assert_eq!(
        decode(0xD508871F),
        Instruction::Tlbi {
            crm: 7,
            op2: 0,
            rt: 31
        }
    );
    assert_eq!(
        decode(0xD5088723),
        Instruction::Tlbi {
            crm: 7,
            op2: 1,
            rt: 3
        }
    );
}

#[test]
fn decode_exclusive_and_acquire_release() {
    assert_eq!(
        decode(0xC85F7C20),
        Instruction::Ldxr {
            size: 8,
            rt: 0,
            rn: 1,
            acquire: false
        }
    );
    assert_eq!(
        decode(0xC8027C20),
        Instruction::Stxr {
            size: 8,
            rs: 2,
            rt: 0,
            rn: 1,
            release: false
        }
    );
    assert_eq!(
        decode(0xC8DFFC20),
        Instruction::Ldar {
            size: 8,
            rt: 0,
            rn: 1
        }
    );
    assert_eq!(
        decode(0xC89FFC20),
        Instruction::Stlr {
            size: 8,
            rt: 0,
            rn: 1
        }
    );
}

#[test]
fn decode_logical_immediate_32_and_64() {
    assert_eq!(
        decode(0xF2401C1F),
        Instruction::AndsImm {
            sf: true,
            rd: 31,
            rn: 0,
            imm: 0xFF
        }
    );
    assert_eq!(
        decode(0x12001C00),
        Instruction::AndImm {
            sf: false,
            rd: 0,
            rn: 0,
            imm: 0xFF
        }
    );
}
