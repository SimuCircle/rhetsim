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
