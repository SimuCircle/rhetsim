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
    assert_eq!(decode(0xD503205F), Instruction::Nop); // WFE: event hint
    assert_eq!(decode(0xD503207F), Instruction::Wfi);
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

#[test]
fn decode_fp_simd_lse_and_cache_extensions() {
    use rhetsim_cpu_arm::decode::Instruction;
    let words: &[(u32, &str)] = &[
        (0x1E61_2802, "fadd d2, d0, d1"),
        (0x1F41_0804, "fmadd d4, d0, d1, d2"),
        (0x1F41_8805, "fmsub d5, d0, d1, d2"),
        (0x1F61_0806, "fnmadd d6, d0, d1, d2"),
        (0x1F61_8807, "fnmsub d7, d0, d1, d2"),
        (0x1E21_282B, "fadd s11, s1, s1"),
        (0x1E61_3803, "fsub d3, d0, d1"),
        (0x1E61_0804, "fmul d4, d0, d1"),
        (0x1E60_1825, "fdiv d5, d1, d0"),
        (0x1E60_8825, "fnmul d5, d1, d0"),
        (0x1E61_C086, "fsqrt d6, d4"),
        (0x1E60_4067, "fabs d7, d3"),
        (0x1E61_4068, "fneg d8, d3"),
        (0x1E61_4802, "fmax d2, d0, d1"),
        (0x1E61_5803, "fmin d3, d0, d1"),
        (0x1E61_6804, "fmaxnm d4, d0, d1"),
        (0x1E61_7805, "fminnm d5, d0, d1"),
        (0x1E61_2000, "fcmp d0, d1"),
        (0x1E60_2008, "fcmp d0, #0.0"),
        (0x1E61_2010, "fcmpe d0, d1"),
        (0x1E61_BC10, "fcsel d16, d0, d1, lt"),
        (0x1E60_4020, "fmov d0, d1"),
        (0x1E6E_1000, "fmov d0, #1.0"),
        (0x9E67_0000, "fmov d0, x0"),
        (0x9E66_0042, "fmov x2, d2"),
        (0x1E62_404C, "fcvt s12, d2"),
        (0x1E22_C18D, "fcvt d13, s12"),
        (0x9E78_01ED, "fcvtzs x13, d15"),
        (0x1E62_016E, "scvtf d14, w11"),
        (0x1E66_41F5, "frinta d21, d15"),
        (0x3DC0_0000, "ldr q0, [x0]"),
        (0x3D80_0820, "str q0, [x1, #32]"),
        (0xFD40_0801, "ldr d1, [x0, #16]"),
        (0xBD00_0821, "str s1, [x1, #8]"),
        (0xAD40_0C02, "ldp q2, q3, [x0]"),
        (0xAD81_0C22, "stp q2, q3, [x1, #32]!"),
        (0x3CC1_0406, "ldr q6, [x0], #16"),
        (0x4F00_0420, "movi v0.4s, #1"),
        (0x4F07_E7E1, "movi v1.16b, #0xff"),
        (0x6F00_E402, "movi v2.2d, #0"),
        (0x4E0C_0403, "dup v3.4s, v0.s[1]"),
        (0x4E04_0C44, "dup v4.4s, w2"),
        (0x4EA3_8405, "add v5.4s, v0.4s, v3.4s"),
        (0x6EA0_84A6, "sub v6.4s, v5.4s, v0.4s"),
        (0x4E25_1CA7, "and v7.16b, v5.16b, v5.16b"),
        (0x4EA6_1CA8, "orr v8.16b, v5.16b, v6.16b"),
        (0x6E26_1D09, "eor v9.16b, v8.16b, v6.16b"),
        (0x6E24_DC8B, "fmul v11.4s, v4.4s, v4.4s"),
        (0x4E24_D48C, "fadd v12.4s, v4.4s, v4.4s"),
        (0x6E20_FC05, "fdiv v5.4s, v0.4s, v0.4s"),
        (0x4EA0_D404, "fsub v4.4s, v0.4s, v0.4s"),
        (0x4E20_F406, "fmax v6.4s, v0.4s, v0.4s"),
        (0x4EA0_F407, "fmin v7.4s, v0.4s, v0.4s"),
        (0x4E20_C408, "fmaxnm v8.4s, v0.4s, v0.4s"),
        (0x4EA0_C409, "fminnm v9.4s, v0.4s, v0.4s"),
        (0x4E21_CC02, "fmla v2.4s, v0.4s, v1.4s"),
        (0x4EA1_CC03, "fmls v3.4s, v0.4s, v1.4s"),
        (0x4EA5_9C88, "mul v8.4s, v4.4s, v5.4s"),
        (0x4EA5_9486, "mla v6.4s, v4.4s, v5.4s"),
        (0x6EA5_9487, "mls v7.4s, v4.4s, v5.4s"),
        (0x4E6D_CD8E, "fmla v14.2d, v12.2d, v13.2d"),
        (0x4E35_9E93, "mul v19.16b, v20.16b, v21.16b"),
        (0x4C40_780D, "ld1 {v13.4s}, [x0]"),
        (0x4C00_786D, "st1 {v13.4s}, [x3]"),
        (0x4C40_700E, "ld1 {v14.16b}, [x0]"),
        (0x4CDF_740F, "ld1 {v15.8h}, [x0], #16"),
        (0xF820_0041, "ldadd x0, x1, [x2]"),
        (0xB823_00A4, "ldadd w3, w4, [x5]"),
        (0x3820_0041, "ldaddb w0, w1, [x2]"),
        (0x7824_0065, "ldaddh w4, w5, [x3]"),
        (0xF820_1041, "ldclr x0, x1, [x2]"),
        (0xF820_2041, "ldeor x0, x1, [x2]"),
        (0xF820_3041, "ldset x0, x1, [x2]"),
        (0xF820_4041, "ldsmax x0, x1, [x2]"),
        (0xF820_5041, "ldsmin x0, x1, [x2]"),
        (0xF820_6041, "ldumax x0, x1, [x2]"),
        (0xF820_7041, "ldumin x0, x1, [x2]"),
        (0xF820_8041, "swp x0, x1, [x2]"),
        (0xF820_005F, "stadd x0, [x2]"),
        (0xF8E0_0041, "ldaddal x0, x1, [x2]"),
        (0xC8A0_7C41, "cas x0, x1, [x2]"),
        (0xC8E0_7C41, "casa x0, x1, [x2]"),
        (0xC8A0_FC41, "casl x0, x1, [x2]"),
        (0xC8E0_FC41, "casal x0, x1, [x2]"),
        (0x08A0_7C41, "casb w0, w1, [x2]"),
        (0x48A4_7C65, "cash w4, w5, [x3]"),
        (0x88A7_7CC8, "cas w7, w8, [x6]"),
        (0xF8BF_C020, "ldapr x0, [x1]"),
        (0x38BF_C0E8, "ldaprb w8, [x7]"),
        (0xD50B_7420, "dc zva, x0"),
        (0xD50B_7E21, "dc civac, x1"),
        (0xD50B_7A20, "dc cvac, x0"),
        (0xD50B_7520, "ic ivau, x0"),
        (0xD508_751F, "ic iallu"),
        (0xD53B_4403, "mrs x3, fpcr"),
        (0xD51B_4424, "msr fpsr, x4"),
    ];
    for &(word, disasm) in words {
        let decoded = decode(word);
        assert!(
            !matches!(decoded, Instruction::Unknown(_)),
            "{disasm} (0x{word:08X}) decoded as Unknown"
        );
    }
}

#[test]
fn decode_adrp_negative_page_offset() {
    // ADRP X1, #-4096 (imm21 all ones: immlo=3, immhi=0x7ffff)
    assert_eq!(
        decode(0xF0FF_FFE1),
        Instruction::Adrp {
            rd: 1,
            offset: -4096,
        }
    );
}

#[test]
fn decode_extr_and_tbz_forms() {
    // EXTR X5, X1, X2, #16
    assert_eq!(
        decode(0x93C2_4025),
        Instruction::Extr {
            sf: true,
            rd: 5,
            rn: 1,
            rm: 2,
            imm6: 16,
        }
    );
    // TBZ W16, #2, +8
    assert_eq!(
        decode(0x3610_0050),
        Instruction::TestBranch {
            is_64: false,
            nz: false,
            bit: 2,
            rt: 16,
            offset: 8,
        }
    );
}
