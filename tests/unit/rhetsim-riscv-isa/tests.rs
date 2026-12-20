// Instruction encodings are written with explicit zero fields for clarity.
#![allow(clippy::identity_op)]

use rhetsim_riscv_isa::*;

#[test]
fn decode_addi() {
    let insn = decode(0x02A00093);
    match insn {
        Instruction::OpImm {
            funct3: 0,
            rd: 1,
            rs1: 0,
            imm: 42,
            ..
        } => {}
        other => panic!("unexpected: {:?}", other),
    }
}

#[test]
fn decode_lui() {
    let insn = decode(0x123452B7);
    assert_eq!(
        insn,
        Instruction::Lui {
            rd: 5,
            imm: 0x12345000
        }
    );
}

#[test]
fn decode_sw() {
    let insn = decode(0x00112023);
    assert_eq!(
        insn,
        Instruction::Store {
            funct3: 2,
            rs1: 2,
            rs2: 1,
            offset: 0
        }
    );
}

#[test]
fn decode_beq() {
    let insn = decode(0x00008463);
    assert_eq!(
        insn,
        Instruction::Branch {
            funct3: 0,
            rs1: 1,
            rs2: 0,
            offset: 8
        }
    );
}

#[test]
fn decode_ecall() {
    assert_eq!(decode(0x00000073), Instruction::Ecall);
}

#[test]
fn decode_jal() {
    let insn = decode(0x000000EF);
    assert_eq!(insn, Instruction::Jal { rd: 1, offset: 0 });
}

#[test]
fn decode_negative_imm() {
    let insn = decode(0xFFF00093);
    assert_eq!(
        insn,
        Instruction::OpImm {
            funct3: 0,
            rd: 1,
            rs1: 0,
            imm: -1,
            funct7: 0x7F,
        }
    );
}

#[test]
fn decode_csrrw() {
    // CSRRW x1, mstatus(0x300), x2
    // funct3=001, csr=0x300, rs1=x2, rd=x1
    // 0011_0000_0000_00010_001_00001_1110011
    // [31:20]=0x300, [19:15]=rs1=2, [14:12]=001, [11:7]=rd=1, [6:0]=0x73
    let raw = (0x300 << 20) | (2 << 15) | (1 << 12) | (1 << 7) | 0x73;
    let insn = decode(raw);
    match insn {
        Instruction::Csr {
            funct3: 1,
            rd: 1,
            rs1: 2,
            csr: 0x300,
        } => {}
        other => panic!("unexpected: {:?}", other),
    }
}

#[test]
fn decode_mret() {
    // MRET: 0x30200073
    assert_eq!(decode(0x30200073), Instruction::Mret);
}

#[test]
fn decode_c_addi() {
    // C.ADDI x15, x15, -1 → 0x17FD (bit12=1, imm[4:0]=0x1F, rd=15)
    // bits: 000 1 01111 11101 01
    let insn = decode_compressed(0x17FD);
    assert_eq!(
        insn,
        Instruction::OpImm {
            funct3: 0,
            rd: 15,
            rs1: 15,
            imm: -1,
            funct7: 0
        }
    );
}

#[test]
fn decode_c_fld() {
    // C.FLD f8, 24(x9): funct3=001, uimm[5:3]=011, rs1'=x9, uimm[7:6]=00
    let half: u16 = (0b001 << 13) | (0b011 << 10) | (1 << 7) | (0 << 5) | (0 << 2) | 0b00;
    assert_eq!(
        decode_compressed(half),
        Instruction::FpLoad {
            width: 8,
            rd: 8,
            rs1: 9,
            offset: 24
        }
    );
}

#[test]
fn decode_c_fsd() {
    // C.FSD f8, 24(x9): funct3=101, uimm[5:3]=011, rs1'=x9, uimm[7:6]=00
    let half: u16 = (0b101 << 13) | (0b011 << 10) | (1 << 7) | (0 << 5) | (0 << 2) | 0b00;
    assert_eq!(
        decode_compressed(half),
        Instruction::FpStore {
            width: 8,
            rs1: 9,
            rs2: 8,
            offset: 24
        }
    );
}

#[test]
fn decode_c_fldsp() {
    // C.FLDSP f13, 16(sp): funct3=001, uimm[4:3]=10, rd=13
    let half: u16 = (0b001 << 13) | (13 << 7) | (0b10 << 5) | 0b10;
    assert_eq!(
        decode_compressed(half),
        Instruction::FpLoad {
            width: 8,
            rd: 13,
            rs1: 2,
            offset: 16
        }
    );
}

#[test]
fn decode_c_fsdsp() {
    // C.FSDSP f13, 16(sp): funct3=101, uimm[5:3]=010, rs2=13
    let half: u16 = (0b101 << 13) | (0b010 << 10) | (13 << 2) | 0b10;
    assert_eq!(
        decode_compressed(half),
        Instruction::FpStore {
            width: 8,
            rs1: 2,
            rs2: 13,
            offset: 16
        }
    );
}

#[test]
fn decode_c_li() {
    // C.LI x10, 7 → addi x10, x0, 7
    // funct3=010, imm[5]=0, rd=10, imm[4:0]=00111, op=01
    let half: u16 = (0b010 << 13) | (0 << 12) | (10 << 7) | (0b00111 << 2) | 0b01;
    let insn = decode_compressed(half);
    assert_eq!(
        insn,
        Instruction::OpImm {
            funct3: 0,
            rd: 10,
            rs1: 0,
            imm: 7,
            funct7: 0
        }
    );
}

#[test]
fn decode_c_mv() {
    // C.MV x1, x2 → add x1, x0, x2
    // funct3=100, bit12=0, rd=1, rs2=2, op=10
    let half: u16 = (0b100 << 13) | (0 << 12) | (1 << 7) | (2 << 2) | 0b10;
    let insn = decode_compressed(half);
    assert_eq!(
        insn,
        Instruction::Op {
            funct3: 0,
            funct7: 0,
            rd: 1,
            rs1: 0,
            rs2: 2
        }
    );
}

#[test]
fn decode_c_jr() {
    // C.JR x1 → jalr x0, 0(x1)
    // funct3=100, bit12=0, rs1=1, rs2=0, op=10
    let half: u16 = (0b100 << 13) | (0 << 12) | (1 << 7) | (0 << 2) | 0b10;
    let insn = decode_compressed(half);
    assert_eq!(
        insn,
        Instruction::Jalr {
            rd: 0,
            rs1: 1,
            offset: 0
        }
    );
}

#[test]
fn decode_c_jalr() {
    // C.JALR x5 → jalr x1, 0(x5)
    // funct3=100, bit12=1, rs1=5, rs2=0, op=10
    let half: u16 = (0b100 << 13) | (1 << 12) | (5 << 7) | (0 << 2) | 0b10;
    let insn = decode_compressed(half);
    assert_eq!(
        insn,
        Instruction::Jalr {
            rd: 1,
            rs1: 5,
            offset: 0
        }
    );
}

#[test]
fn decode_c_add() {
    // C.ADD x1, x1, x2 → add x1, x1, x2
    // funct3=100, bit12=1, rd=1, rs2=2, op=10
    let half: u16 = (0b100 << 13) | (1 << 12) | (1 << 7) | (2 << 2) | 0b10;
    let insn = decode_compressed(half);
    assert_eq!(
        insn,
        Instruction::Op {
            funct3: 0,
            funct7: 0,
            rd: 1,
            rs1: 1,
            rs2: 2
        }
    );
}

#[test]
fn decode_c_lwsp() {
    // C.LWSP x10, 4(sp) → lw x10, 4(x2)
    // offset=4: offset[4:2]=001 → bits[6:4]=001, offset[5]=0 → bit12=0, offset[7:6]=00 → bits[3:2]=00
    let half: u16 = (0b010 << 13) | (0 << 12) | (10 << 7) | (0b001 << 4) | (0b00 << 2) | 0b10;
    let insn = decode_compressed(half);
    assert_eq!(
        insn,
        Instruction::Load {
            funct3: 2,
            rd: 10,
            rs1: 2,
            offset: 4
        }
    );
}

#[test]
fn decode_c_ebreak() {
    // C.EBREAK: funct3=100, bit12=1, rd=0, rs2=0, op=10
    let half: u16 = (0b100 << 13) | (1 << 12) | (0 << 7) | (0 << 2) | 0b10;
    let insn = decode_compressed(half);
    assert_eq!(insn, Instruction::Ebreak);
}

#[test]
fn decode_amo_add_w() {
    // AMOADD.W rd=1, rs1=2, rs2=3, aq=0, rl=0
    // funct5=00000, aq=0, rl=0, rs2=3, rs1=2, funct3=010, rd=1, opcode=0101111
    let raw = (0b00000 << 27) | (3 << 20) | (2 << 15) | (0b010 << 12) | (1 << 7) | 0x2F;
    let insn = decode(raw);
    match insn {
        Instruction::Amo {
            funct5: 0,
            aq: false,
            rl: false,
            funct3: 2,
            rd: 1,
            rs1: 2,
            rs2: 3,
        } => {}
        other => panic!("unexpected: {:?}", other),
    }
}

#[test]
fn reserved_encodings_decode_unknown() {
    let reserved = [
        // JALR funct3 != 0
        (1 << 12) | (1 << 7) | 0x67,
        // Branch funct3=2/3
        (2 << 12) | 0x63,
        (3 << 12) | 0x63,
        // Load funct3=7, Store funct3=4
        (7 << 12) | (1 << 7) | 0x03,
        (4 << 12) | 0x23,
        // OP invalid funct7/funct3 pairing
        (0x7F << 25) | (2 << 15) | (1 << 7) | 0x33,
        (0x20 << 25) | (1 << 12) | (1 << 7) | 0x33,
        // SLLI/SRLI with reserved funct6
        (0x02 << 25) | (1 << 12) | (1 << 7) | 0x13,
        (0x22 << 25) | (5 << 12) | (1 << 7) | 0x13,
        // OP-IMM-32 / OP-32 reserved encodings
        (0x01 << 25) | (1 << 12) | (1 << 7) | 0x1B,
        (0x04 << 25) | (5 << 12) | (1 << 7) | 0x1B,
        (2 << 12) | (1 << 7) | 0x3B,
        (0x01 << 25) | (2 << 12) | (1 << 7) | 0x3B,
        // CSR funct3=4
        (0x340 << 20) | (4 << 12) | (1 << 7) | 0x73,
        // FENCE funct3=3/4
        (3 << 12) | (1 << 7) | 0x0F,
        (4 << 12) | 0x0F,
        // AMO invalid funct3/funct5 and LR with rs2 != 0
        (0x00 << 27) | (3 << 20) | (2 << 15) | (1 << 12) | (1 << 7) | 0x2F,
        (0x05 << 27) | (3 << 20) | (2 << 15) | (2 << 12) | (1 << 7) | 0x2F,
        (0x02 << 27) | (3 << 20) | (2 << 15) | (2 << 12) | (1 << 7) | 0x2F,
    ];
    for raw in reserved {
        assert!(
            matches!(decode(raw), Instruction::Unknown(_)),
            "{raw:#010x} decoded as {:?}",
            decode(raw)
        );
    }
}
