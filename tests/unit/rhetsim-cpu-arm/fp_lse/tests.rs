//! D2-4: scalar FP, minimal NEON, LSE atomics and cache maintenance.

#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::mem::MemTarget;
use rhetsim_cpu_arm::cpu::ArmCpu;
use std::sync::Arc;
use support::cpu::arm_cpu_with_ram;

fn movz(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xD280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn wfi() -> u32 {
    0xD503_207F
}

fn image(insns: &[u32]) -> Vec<u8> {
    insns.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn cpu_with(insns: &[u32], jit: bool) -> ArmCpu {
    let mut cpu = arm_cpu_with_ram("fp-lse", 65536, 0);
    cpu.load_binary(&image(insns), 0);
    cpu.set_pc(0);
    if jit {
        cpu.set_jit_hot_threshold(1);
        cpu.set_jit_enabled(true);
    } else {
        cpu.set_jit_enabled(false);
    }
    cpu
}

fn run_pair(insns: &[u32]) -> (ArmCpu, ArmCpu) {
    let mut interp = cpu_with(insns, false);
    interp.exec(5000).unwrap();
    let mut jit = cpu_with(insns, true);
    jit.exec(5000).unwrap();
    assert!(
        interp.is_waiting_for_interrupt(),
        "interpreter did not stop at WFI pc={:#x}",
        interp.pc()
    );
    assert!(
        jit.is_waiting_for_interrupt(),
        "JIT did not stop at WFI pc={:#x}",
        jit.pc()
    );
    for reg in 0..31 {
        assert_eq!(jit.reg(reg), interp.reg(reg), "x{reg}");
    }
    assert_eq!(jit.sp(), interp.sp());
    assert_eq!(jit.pc(), interp.pc());
    assert_eq!(jit.nzcv(), interp.nzcv());
    assert_eq!(jit.fp_simd.v, interp.fp_simd.v, "SIMD registers");
    (interp, jit)
}

fn run_with_init(insns: &[u32], jit: bool, init: &[(u64, u64)]) -> ArmCpu {
    let mut cpu = cpu_with(insns, jit);
    for &(addr, value) in init {
        cpu.mem_write(addr, 8, value).unwrap();
    }
    cpu.exec(5000).unwrap();
    assert!(cpu.is_waiting_for_interrupt(), "pc={:#x}", cpu.pc());
    cpu
}

fn assert_parity(interp: &ArmCpu, jit: &ArmCpu) {
    for reg in 0..31 {
        assert_eq!(jit.reg(reg), interp.reg(reg), "x{reg}");
    }
    assert_eq!(jit.pc(), interp.pc());
    assert_eq!(jit.nzcv(), interp.nzcv());
    assert_eq!(jit.fp_simd.v, interp.fp_simd.v, "SIMD registers");
    assert!(
        jit.jit_stats().is_some_and(|(compiled, _, _)| compiled > 0),
        "JIT compiled no blocks"
    );
}

fn f64_bits(value: f64) -> u64 {
    value.to_bits()
}

#[test]
fn scalar_fp_arithmetic_conversions_and_compare() {
    let insns = [
        movz(0, 0x4000, 48), // 2.0
        movz(1, 0x4008, 48), // 3.0
        0x9E67_0000,         // fmov d0, x0
        0x9E67_0021,         // fmov d1, x1
        0x1E61_2802,         // fadd d2, d0, d1  (5.0)
        0x1E61_3803,         // fsub d3, d0, d1  (-1.0)
        0x1E61_0804,         // fmul d4, d0, d1  (6.0)
        0x1E60_1825,         // fdiv d5, d1, d0  (1.5)
        0x1E61_C086,         // fsqrt d6, d4
        0x1E60_C067,         // fabs d7, d3
        0x1E61_4068,         // fneg d8, d3
        0x9E66_0042,         // fmov x2, d2
        0x9E66_0063,         // fmov x3, d3
        0x9E66_0084,         // fmov x4, d4
        0x9E66_00A5,         // fmov x5, d5
        0x9E66_00C6,         // fmov x6, d6
        0x9E66_00E7,         // fmov x7, d7
        0x9E66_0108,         // fmov x8, d8
        0x1E2E_1009,         // fmov s9, #1.0
        0x1E20_100A,         // fmov s10, #2.0
        0x1E2A_292B,         // fadd s11, s9, s10
        0x1E26_0169,         // fmov w9, s11
        0x1E62_404C,         // fcvt s12, d2
        0x1E22_C18D,         // fcvt d13, s12
        0x9E66_01AA,         // fmov x10, d13
        movz(11, 5, 0),
        0x1E62_016E,          // scvtf d14, w11
        0x9E66_01CB,          // fmov x11, d14
        movz(12, 0x400C, 48), // 3.5
        0x9E67_018F,          // fmov d15, x12
        0x9E78_01ED,          // fcvtzs x13, d15
        0x9E79_01EE,          // fcvtzu x14, d15
        0x1E61_2000,          // fcmp d0, d1 (2.0 < 3.0)
        0x1E61_BC10,          // fcsel d16, d0, d1, lt
        0x9E66_020F,          // fmov x15, d16
        0x1E65_41F1,          // frintm d17, d15
        0x1E64_C1F2,          // frintp d18, d15
        0x1E65_C1F3,          // frintz d19, d15
        0x1E64_41F4,          // frintn d20, d15
        0x1E66_41F5,          // frinta d21, d15
        0x9E66_0230,          // fmov x16, d17
        0x9E66_0251,          // fmov x17, d18
        0x9E66_0272,          // fmov x18, d19
        0x9E66_0293,          // fmov x19, d20
        0x9E66_02B4,          // fmov x20, d21
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    assert!(jit.jit_stats().is_some_and(|(compiled, _, _)| compiled > 0));
    assert_eq!(interp.reg(2), f64_bits(5.0));
    assert_eq!(interp.reg(3), f64_bits(-1.0));
    assert_eq!(interp.reg(4), f64_bits(6.0));
    assert_eq!(interp.reg(5), f64_bits(1.5));
    assert!((f64::from_bits(interp.reg(6)) - 6.0_f64.sqrt()).abs() < 1e-12);
    assert_eq!(interp.reg(7), f64_bits(1.0));
    assert_eq!(interp.reg(8), f64_bits(1.0));
    assert_eq!(interp.reg(9), 0x4040_0000); // 3.0f32
    assert_eq!(interp.reg(10), f64_bits(5.0));
    assert_eq!(interp.reg(11), f64_bits(5.0));
    assert_eq!(interp.reg(13), 3);
    assert_eq!(interp.reg(14), 3);
    assert_eq!(interp.nzcv(), 0x8000_0000, "fcmp less");
    assert_eq!(interp.reg(15), f64_bits(2.0), "fcsel lt selects d0");
    assert_eq!(interp.reg(16), f64_bits(3.0));
    assert_eq!(interp.reg(17), f64_bits(4.0));
    assert_eq!(interp.reg(18), f64_bits(3.0));
    assert_eq!(interp.reg(19), f64_bits(4.0));
    assert_eq!(interp.reg(20), f64_bits(4.0));
}

#[test]
fn fp_memory_and_vector_instructions() {
    let insns = [
        movz(0, 0x1000, 0),
        movz(1, 0x2000, 0),
        movz(2, 0x3F80, 16), // 1.0f32 bits
        0x3DC0_0000,         // ldr q0, [x0]
        0x3D80_2020,         // str q0, [x1, #128]
        0x4F00_0420,         // movi v0.4s, #1
        0x4E0C_0403,         // dup v3.4s, v0.s[1]
        0x4E04_0C44,         // dup v4.4s, w2
        0x4EA3_8405,         // add v5.4s, v0.4s, v3.4s
        0x6EA0_84A6,         // sub v6.4s, v5.4s, v0.4s
        0x4E25_1CA7,         // and v7.16b, v5.16b, v5.16b
        0x4EA6_1CA8,         // orr v8.16b, v5.16b, v6.16b
        0x6E26_1D09,         // eor v9.16b, v8.16b, v6.16b
        0x4EE2_844A,         // add v10.2d, v2.2d, v2.2d
        0x6E24_DC8B,         // fmul v11.4s, v4.4s, v4.4s
        0x4E24_D48C,         // fadd v12.4s, v4.4s, v4.4s
        0x3D80_0025,         // str q5, [x1]
        0x3D80_0426,         // str q6, [x1, #16]
        0x3D80_0827,         // str q7, [x1, #32]
        0x3D80_0C28,         // str q8, [x1, #48]
        0x3D80_1029,         // str q9, [x1, #64]
        0x3D80_142A,         // str q10, [x1, #80]
        0x3D80_182B,         // str q11, [x1, #96]
        0x3D80_1C2C,         // str q12, [x1, #112]
        0x4C40_780D,         // ld1 {v13.4s}, [x0]
        movz(3, 0x3000, 0),
        0x4C00_786D, // st1 {v13.4s}, [x3]
        0x4C40_700E, // ld1 {v14.16b}, [x0]
        wfi(),
    ];
    let init = [
        (0x1000u64, 0x0000_0002_0000_0001u64),
        (0x1008u64, 0x0000_0004_0000_0003u64),
    ];
    let cpu = run_with_init(&insns, false, &init);
    let jit = run_with_init(&insns, true, &init);
    assert_parity(&cpu, &jit);
    assert_eq!(jit.read_memory(0x2000, 8), 0x0000_0002_0000_0002);
    assert_eq!(jit.read_memory(0x3000, 8), 0x0000_0002_0000_0001);
    // ldr q / str q copy at 0x2080
    assert_eq!(cpu.read_memory(0x2080, 8), 0x0000_0002_0000_0001);
    assert_eq!(cpu.read_memory(0x2088, 8), 0x0000_0004_0000_0003);
    // v5 = 2 lanes
    assert_eq!(cpu.read_memory(0x2000, 8), 0x0000_0002_0000_0002);
    assert_eq!(cpu.read_memory(0x2008, 8), 0x0000_0002_0000_0002);
    // v6 = 1 lanes
    assert_eq!(cpu.read_memory(0x2010, 8), 0x0000_0001_0000_0001);
    assert_eq!(cpu.read_memory(0x2018, 8), 0x0000_0001_0000_0001);
    // v7 = v5 & v4(2) = 2 lanes
    assert_eq!(cpu.read_memory(0x2020, 8), 0x0000_0002_0000_0002);
    // v8 = 2 | 1 = 3 lanes
    assert_eq!(cpu.read_memory(0x2030, 8), 0x0000_0003_0000_0003);
    // v9 = 3 ^ 1 = 2 lanes
    assert_eq!(cpu.read_memory(0x2040, 8), 0x0000_0002_0000_0002);
    // v10 = 0
    assert_eq!(cpu.read_memory(0x2050, 8), 0);
    // v11 = 1.0f32 lanes
    let one = u64::from(1.0f32.to_bits());
    assert_eq!(cpu.read_memory(0x2060, 8), one | (one << 32));
    // v12 = 2.0f32 lanes
    let two = u64::from(2.0f32.to_bits());
    assert_eq!(cpu.read_memory(0x2070, 8), two | (two << 32));
    // ld1/st1 copy of 4s lanes [1,2,3,4] to 0x3000
    assert_eq!(cpu.read_memory(0x3000, 8), 0x0000_0002_0000_0001);
    assert_eq!(cpu.read_memory(0x3008, 8), 0x0000_0004_0000_0003);
    assert_eq!(cpu.fp_simd.v[14][0], 0x0000_0002_0000_0001);
    assert_eq!(cpu.fp_simd.v[14][1], 0x0000_0004_0000_0003);
}

#[test]
fn lse_atomics_and_cache_maintenance() {
    let insns = [
        movz(2, 0x3000, 0),
        movz(0, 7, 0),
        0xF820_0041, // ldadd x0, x1, [x2]
        0xF820_1041, // ldclr x0, x1, [x2]
        0xF820_2041, // ldeor x0, x1, [x2]
        0xF820_3041, // ldset x0, x1, [x2]
        0xF820_4041, // ldsmax x0, x1, [x2]
        0xF820_5041, // ldsmin x0, x1, [x2]
        0xF820_6041, // ldumax x0, x1, [x2]
        0xF820_7041, // ldumin x0, x1, [x2]
        0xF820_8041, // swp x0, x1, [x2]
        0xF820_005F, // stadd x0, [x2]
        0xF940_004B, // ldr x11, [x2]
        0xD280_0C86, // movz x6, #100
        0xF900_0046, // str x6, [x2]
        0xD280_0C87, // movz x7, #100
        0xD280_1908, // movz x8, #200
        0xC8A7_7C48, // cas x7, x8, [x2]
        0xD280_0029, // movz x9, #1
        0xC8A9_7C48, // cas x9, x8, [x2]
        0xF940_004A, // ldr x10, [x2]
        wfi(),
    ];
    let init = [(0x3000u64, 10u64)];
    let cpu = run_with_init(&insns, false, &init);
    let jit = run_with_init(&insns, true, &init);
    assert_parity(&cpu, &jit);
    assert_eq!(jit.reg(10), 200);
    assert_eq!(cpu.reg(1), 7, "swp old");
    assert_eq!(cpu.reg(7), 100, "cas matched old");
    assert_eq!(cpu.reg(9), 200, "cas mismatch old");
    assert_eq!(cpu.reg(8), 200, "new value preserved");
    assert_eq!(cpu.reg(11), 14, "stadd result");
    assert_eq!(cpu.reg(10), 200, "final memory value");
}

#[test]
fn lse_subword_and_ldapr() {
    let program = [
        movz(2, 0x3000, 0),
        0x5280_0440, // movz w0, #0x22
        0x3820_0041, // ldaddb w0, w1, [x2]
        movz(3, 0x3008, 0),
        0x5280_0224, // movz w4, #0x11
        0x7824_0065, // ldaddh w4, w5, [x3]
        movz(9, 0x3010, 0),
        0xF8BF_C126, // ldapr x6, [x9]
        movz(7, 0x3018, 0),
        0x38BF_C0E8, // ldaprb w8, [x7]
        wfi(),
    ];
    let init = [
        (0x3000u64, 0x1111_1111_1111_1112u64),
        (0x3008u64, 0x2222_2222_2222_3334u64),
        (0x3010u64, 0xDEAD_BEEF_CAFE_BABEu64),
        (0x3018u64, 0x1122_3344_5566_7788u64),
    ];
    let cpu = run_with_init(&program, false, &init);
    let jit = run_with_init(&program, true, &init);
    assert_parity(&cpu, &jit);
    assert_eq!(jit.reg(6), 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(cpu.reg(1), 0x12, "old byte zero-extended");
    assert_eq!(cpu.read_memory(0x3000, 8) & 0xFF, 0x34);
    assert_eq!(cpu.reg(5), 0x3334, "old halfword");
    assert_eq!(
        cpu.read_memory(0x3008, 8) & 0xFFFF,
        (0x3334u64 + 0x11) & 0xFFFF
    );
    assert_eq!(cpu.reg(6), 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(cpu.reg(8), 0x88);
}

#[test]
fn dc_zva_zeros_cache_line_and_ic_ivau_runs() {
    let insns = [
        movz(0, 0x4000, 0),
        0xD50B_7420, // dc zva, x0
        movz(1, 0x4000, 0),
        0xD50B_7521, // ic ivau, x1
        0xD508_751F, // ic iallu
        wfi(),
    ];
    let mut cpu = cpu_with(&insns, false);
    let mut jit = cpu_with(&insns, true);
    for target in [&mut cpu, &mut jit] {
        for offset in 0..64u64 {
            target.mem_write(0x4000 + offset, 1, 0xAA).unwrap();
        }
        target.mem_write(0x4040, 8, 0x5555_5555_5555_5555).unwrap();
        target.exec(5000).unwrap();
        assert!(target.is_waiting_for_interrupt());
    }
    assert_eq!(jit.read_memory(0x4000, 8), 0);
    for offset in 0..64u64 {
        assert_eq!(
            cpu.mem_read(0x4000 + offset, 1).unwrap(),
            0,
            "byte {offset}"
        );
    }
    assert_eq!(cpu.mem_read(0x4040, 8).unwrap(), 0x5555_5555_5555_5555);
}

#[test]
fn fp_load_store_pairs_and_prepost_index() {
    let insns = [
        movz(0, 0x1000, 0),
        movz(1, 0x2000, 0),
        0x3DC0_0000, // ldr q0, [x0]
        0x3D80_0020, // str q0, [x1]
        0xFD40_0801, // ldr d1, [x0, #16]
        0xBD00_0821, // str s1, [x1, #8]
        0xAD40_0C02, // ldp q2, q3, [x0]
        0xAD81_0C22, // stp q2, q3, [x1, #32]!
        0x3CC1_0406, // ldr q6, [x0], #16
        0x3D80_0426, // str q6, [x1, #16]
        wfi(),
    ];
    let init = [
        (0x1000u64, 0x0000_0002_0000_0001u64),
        (0x1008u64, 0x0000_0004_0000_0003u64),
        (0x1010u64, 0x1122_3344_5566_7788u64),
        (0x1018u64, 0x99AA_BBCC_DDEE_FF00u64),
    ];
    let interp = run_with_init(&insns, false, &init);
    let jit = run_with_init(&insns, true, &init);
    assert_parity(&interp, &jit);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.read_memory(0x2000, 8), 0x0000_0002_0000_0001);
        assert_eq!(cpu.read_memory(0x2008, 8), 0x0000_0004_5566_7788);
        assert_eq!(cpu.reg(1), 0x2020, "stp pre-index writeback");
        assert_eq!(cpu.reg(0), 0x1010, "ldr post-index writeback");
        assert_eq!(cpu.read_memory(0x2010, 8), 0);
        assert_eq!(cpu.read_memory(0x2020, 8), 0x0000_0002_0000_0001);
        assert_eq!(cpu.read_memory(0x2030, 8), 0x0000_0002_0000_0001);
    }
}

#[test]
fn fpcr_fpsr_and_nan_minmax() {
    let insns = [
        0xD2E8_0000,         // movz x0, #0x4000, lsl #48
        0x9E67_0000,         // fmov d0, x0
        movz(1, 0x4000, 48), // 2.0
        0x9E67_0021,         // fmov d1, x1
        0x1E61_4802,         // fmax d2, d0, d1
        0x1E61_5803,         // fmin d3, d0, d1
        0x1E61_6804,         // fmaxnm d4, d0, d1
        0x1E61_7805,         // fminnm d5, d0, d1
        0x9E66_0042,         // fmov x2, d2
        0x9E66_0063,         // fmov x3, d3
        0x9E66_0084,         // fmov x4, d4
        0x9E66_00A5,         // fmov x5, d5
        movz(6, 0x4000, 16), // 0x40000000
        0xD51B_4406,         // msr fpcr, x6
        0xD53B_4407,         // mrs x7, fpcr
        movz(6, 0x80, 0),
        0xD51B_4426, // msr fpsr, x6
        0xD53B_4428, // mrs x8, fpsr
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    assert!(jit.jit_stats().is_some_and(|(compiled, _, _)| compiled > 0));
    assert_eq!(interp.reg(2), f64_bits(2.0));
    assert_eq!(interp.reg(3), f64_bits(2.0));
    assert_eq!(interp.reg(4), f64_bits(2.0));
    assert_eq!(interp.reg(5), f64_bits(2.0));
    assert_eq!(interp.reg(7), 0x4000_0000);
    assert_eq!(interp.reg(8), 0x80);
}

#[test]
fn vector_fp_ops_and_movi_modes() {
    let insns = [
        movz(0, 0x1000, 0),
        movz(1, 0x2000, 0),
        0x3DC0_0000, // ldr q0, [x0]
        0x4F07_E7E1, // movi v1.16b, #0xff
        0x6F00_E402, // movi v2.2d, #0
        0x4F00_8423, // movi v3.8h, #1
        0x4EA0_D404, // fsub v4.4s, v0.4s, v0.4s
        0x6E20_FC05, // fdiv v5.4s, v0.4s, v0.4s
        0x4E20_F406, // fmax v6.4s, v0.4s, v0.4s
        0x4EA0_F407, // fmin v7.4s, v0.4s, v0.4s
        0x4E20_C408, // fmaxnm v8.4s, v0.4s, v0.4s
        0x4EA0_C409, // fminnm v9.4s, v0.4s, v0.4s
        0x3D80_0024, // str q4, [x1]
        0x3D80_0425, // str q5, [x1, #16]
        0x3D80_0826, // str q6, [x1, #32]
        0x3D80_0C27, // str q7, [x1, #48]
        0x3D80_1028, // str q8, [x1, #64]
        0x3D80_1429, // str q9, [x1, #80]
        0x3D80_1823, // str q3, [x1, #96]
        0x3D80_1C22, // str q2, [x1, #112]
        wfi(),
    ];
    let one = 1.0f32.to_bits();
    let two = 2.0f32.to_bits();
    let three = 3.0f32.to_bits();
    let four = 4.0f32.to_bits();
    let init = [
        (0x1000u64, u64::from(one) | (u64::from(two) << 32)),
        (0x1008u64, u64::from(three) | (u64::from(four) << 32)),
    ];
    let interp = run_with_init(&insns, false, &init);
    let jit = run_with_init(&insns, true, &init);
    assert_parity(&interp, &jit);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.read_memory(0x2000, 8), 0, "fsub = 0");
        let one_lanes = u64::from(one) | (u64::from(one) << 32);
        assert_eq!(cpu.read_memory(0x2010, 8), one_lanes, "fdiv = 1");
        assert_eq!(cpu.read_memory(0x2018, 8), one_lanes);
        let input_lo = u64::from(one) | (u64::from(two) << 32);
        let input_hi = u64::from(three) | (u64::from(four) << 32);
        assert_eq!(cpu.read_memory(0x2020, 8), input_lo, "fmax");
        assert_eq!(cpu.read_memory(0x2028, 8), input_hi);
        assert_eq!(cpu.read_memory(0x2030, 8), input_lo, "fmin");
        assert_eq!(cpu.read_memory(0x2040, 8), input_lo, "fmaxnm");
        assert_eq!(cpu.read_memory(0x2050, 8), input_lo, "fminnm");
        assert_eq!(cpu.read_memory(0x2060, 8), 0x0001_0001_0001_0001, "movi 8h");
        assert_eq!(cpu.read_memory(0x2068, 8), 0x0001_0001_0001_0001);
        assert_eq!(cpu.read_memory(0x2070, 8), 0, "movi 2d #0");
        assert_eq!(cpu.read_memory(0x2078, 8), 0);
        assert_eq!(cpu.fp_simd.v[1], [u64::MAX, u64::MAX], "movi 16b #0xff");
    }
}

#[test]
fn cas_subword_updates_only_selected_bytes() {
    let program = [
        0xD286_0002, // movz x2, #0x3000
        0x5280_0240, // movz w0, #0x12
        0x5280_1561, // movz w1, #0xab
        0x08A0_7C41, // casb w0, w1, [x2]
        0xD286_0103, // movz x3, #0x3008
        0x5282_4684, // movz w4, #0x1234
        0x5295_79A5, // movz w5, #0xabcd
        0x48A4_7C65, // cash w4, w5, [x3]
        0xD286_0206, // movz x6, #0x3010
        0x5282_4687, // movz w7, #0x1234
        0x528A_CF08, // movz w8, #0x5678
        0x88A7_7CC8, // cas w7, w8, [x6]
        wfi(),
    ];
    let init = [
        (0x3000u64, 0x1111_1111_1111_1112u64),
        (0x3008u64, 0x2222_2222_2222_1234u64),
        (0x3010u64, 0x3333_3333_0000_1234u64),
    ];
    let interp = run_with_init(&program, false, &init);
    let jit = run_with_init(&program, true, &init);
    assert_parity(&interp, &jit);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.read_memory(0x3000, 8), 0x1111_1111_1111_11AB);
        assert_eq!(cpu.read_memory(0x3008, 8), 0x2222_2222_2222_ABCD);
        assert_eq!(cpu.read_memory(0x3010, 8), 0x3333_3333_0000_5678);
        assert_eq!(cpu.reg(0), 0x12);
        assert_eq!(cpu.reg(4), 0x1234);
        assert_eq!(cpu.reg(7), 0x1234);
    }
}

#[test]
fn scalar_fma_and_vector_multiply_accumulate() {
    let insns = [
        0xD282_0000, // movz x0, #0x1000
        0xD284_0001, // movz x1, #0x2000
        movz(10, 0x4000, 48),
        0x9E67_0140, // fmov d0, x10 (2.0)
        movz(11, 0x4008, 48),
        0x9E67_0161, // fmov d1, x11 (3.0)
        movz(12, 0x4010, 48),
        0x9E67_0182, // fmov d2, x12 (4.0)
        0x1F41_0804, // fmadd d4, d0, d1, d2  -> 10.0
        0x1F41_8805, // fmsub d5, d0, d1, d2  -> -2.0
        0x1F61_0806, // fnmadd d6, d0, d1, d2 -> -10.0
        0x1F61_8807, // fnmsub d7, d0, d1, d2 -> 2.0
        0x9E66_008D, // fmov x13, d4
        0x9E66_00AE, // fmov x14, d5
        0x9E66_00CF, // fmov x15, d6
        0x9E66_00F0, // fmov x16, d7
        movz(17, 0x4000, 16),
        0x1E27_0220, // fmov s0, w17 (2.0f)
        movz(18, 0x4040, 16),
        0x1E27_0241, // fmov s1, w18 (3.0f)
        movz(19, 0x4080, 16),
        0x1E27_0262, // fmov s2, w19 (4.0f)
        0x1F01_0808, // fmadd s8, s0, s1, s2 -> 10.0f
        0x1E26_0114, // fmov w20, s8
        0x3DC0_0000, // ldr q0, [x0]
        0x3DC0_0401, // ldr q1, [x0, #16]
        0x3DC0_0802, // ldr q2, [x0, #32]
        0x3DC0_0C03, // ldr q3, [x0, #48]
        0x3DC0_1004, // ldr q4, [x0, #64]
        0x3DC0_1405, // ldr q5, [x0, #80]
        0x3DC0_1806, // ldr q6, [x0, #96]
        0x3DC0_1C07, // ldr q7, [x0, #112]
        0x3DC0_200C, // ldr q12, [x0, #128]
        0x3DC0_240D, // ldr q13, [x0, #144]
        0x3DC0_280E, // ldr q14, [x0, #160]
        0x3DC0_2C0F, // ldr q15, [x0, #176]
        0x3DC0_3011, // ldr q17, [x0, #192]
        0x3DC0_3412, // ldr q18, [x0, #208]
        0x3DC0_3810, // ldr q16, [x0, #224]
        0x3DC0_3C14, // ldr q20, [x0, #240]
        0x3DC0_4015, // ldr q21, [x0, #256]
        0x4E21_CC02, // fmla v2.4s, v0.4s, v1.4s
        0x4EA1_CC03, // fmls v3.4s, v0.4s, v1.4s
        0x4EA5_9C88, // mul v8.4s, v4.4s, v5.4s
        0x4EA5_9486, // mla v6.4s, v4.4s, v5.4s
        0x6EA5_9487, // mls v7.4s, v4.4s, v5.4s
        0x0EA5_9C8B, // mul v11.2s, v4.2s, v5.2s
        0x4E6D_CD8E, // fmla v14.2d, v12.2d, v13.2d
        0x4EED_CD8F, // fmls v15.2d, v12.2d, v13.2d
        0x4E72_9630, // mla v16.8h, v17.8h, v18.8h
        0x4E35_9E93, // mul v19.16b, v20.16b, v21.16b
        0x3D80_0022, // str q2, [x1]
        0x3D80_0423, // str q3, [x1, #16]
        0x3D80_0828, // str q8, [x1, #32]
        0x3D80_0C26, // str q6, [x1, #48]
        0x3D80_1027, // str q7, [x1, #64]
        0x3D80_142B, // str q11, [x1, #80]
        0x3D80_182E, // str q14, [x1, #96]
        0x3D80_1C2F, // str q15, [x1, #112]
        0x3D80_2030, // str q16, [x1, #128]
        0x3D80_2433, // str q19, [x1, #144]
        wfi(),
    ];
    let f32x4 = |lanes: [f32; 4]| -> [u64; 2] {
        [
            u64::from(lanes[0].to_bits()) | (u64::from(lanes[1].to_bits()) << 32),
            u64::from(lanes[2].to_bits()) | (u64::from(lanes[3].to_bits()) << 32),
        ]
    };
    let u32x4 = |lanes: [u32; 4]| -> [u64; 2] {
        [
            u64::from(lanes[0]) | (u64::from(lanes[1]) << 32),
            u64::from(lanes[2]) | (u64::from(lanes[3]) << 32),
        ]
    };
    let u16x8 = |lanes: [u16; 8]| -> [u64; 2] {
        let mut lo = 0u64;
        let mut hi = 0u64;
        for (i, value) in lanes.iter().enumerate() {
            if i < 4 {
                lo |= u64::from(*value) << (16 * i);
            } else {
                hi |= u64::from(*value) << (16 * (i - 4));
            }
        }
        [lo, hi]
    };
    let mut init = Vec::new();
    let mut push_q = |offset: u64, pair: [u64; 2]| {
        init.push((0x1000 + offset, pair[0]));
        init.push((0x1008 + offset, pair[1]));
    };
    push_q(0x00, f32x4([1.0, 2.0, 3.0, 4.0]));
    push_q(0x10, f32x4([2.0; 4]));
    push_q(0x20, f32x4([10.0, 20.0, 30.0, 40.0]));
    push_q(0x30, f32x4([10.0, 20.0, 30.0, 40.0]));
    push_q(0x40, u32x4([3, 4, 5, 6]));
    push_q(0x50, u32x4([7, 8, 9, 10]));
    push_q(0x60, u32x4([100; 4]));
    push_q(0x70, u32x4([100; 4]));
    push_q(0x80, [2.0f64.to_bits(), 3.0f64.to_bits()]);
    push_q(0x90, [4.0f64.to_bits(), 5.0f64.to_bits()]);
    push_q(0xA0, [10.0f64.to_bits(), 20.0f64.to_bits()]);
    push_q(0xB0, [10.0f64.to_bits(), 20.0f64.to_bits()]);
    push_q(0xC0, u16x8([2, 3, 4, 5, 6, 7, 8, 9]));
    push_q(0xD0, u16x8([10; 8]));
    push_q(0xE0, u16x8([100; 8]));
    push_q(0xF0, [0x0202_0202_0202_0202; 2]);
    push_q(0x100, [0x0303_0303_0303_0303; 2]);

    let interp = run_with_init(&insns, false, &init);
    let jit = run_with_init(&insns, true, &init);
    assert_parity(&interp, &jit);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(13), 10.0f64.to_bits());
        assert_eq!(cpu.reg(14), (-2.0f64).to_bits());
        assert_eq!(cpu.reg(15), (-10.0f64).to_bits());
        assert_eq!(cpu.reg(16), 2.0f64.to_bits());
        assert_eq!(cpu.reg(20), u64::from(10.0f32.to_bits()));
        let q2 = f32x4([12.0, 24.0, 36.0, 48.0]);
        let q3 = f32x4([8.0, 16.0, 24.0, 32.0]);
        let q8 = u32x4([21, 32, 45, 60]);
        let q6 = u32x4([121, 132, 145, 160]);
        let q7 = u32x4([79, 68, 55, 40]);
        let q16 = u16x8([120, 130, 140, 150, 160, 170, 180, 190]);
        let expected: [(u64, [u64; 2]); 9] = [
            (0x2000, q2),
            (0x2010, q3),
            (0x2020, q8),
            (0x2030, q6),
            (0x2040, q7),
            (0x2060, [18.0f64.to_bits(), 35.0f64.to_bits()]),
            (0x2070, [2.0f64.to_bits(), 5.0f64.to_bits()]),
            (0x2080, q16),
            (0x2090, [0x0606_0606_0606_0606; 2]),
        ];
        for (addr, pair) in expected {
            assert_eq!(cpu.read_memory(addr, 8), pair[0], "lo @ {addr:#x}");
            assert_eq!(cpu.read_memory(addr + 8, 8), pair[1], "hi @ {addr:#x}");
        }
        assert_eq!(
            cpu.read_memory(0x2050, 8),
            u64::from(21u32) | (u64::from(32u32) << 32),
            "mul v11.2s low half"
        );
    }
}

struct CountingRam {
    data: std::sync::Mutex<Vec<u8>>,
    reads: std::sync::atomic::AtomicUsize,
    writes: std::sync::atomic::AtomicUsize,
    atomic_rmws: std::sync::atomic::AtomicUsize,
    atomic_cass: std::sync::atomic::AtomicUsize,
}

impl CountingRam {
    fn new(size: usize) -> Self {
        Self {
            data: std::sync::Mutex::new(vec![0u8; size]),
            reads: std::sync::atomic::AtomicUsize::new(0),
            writes: std::sync::atomic::AtomicUsize::new(0),
            atomic_rmws: std::sync::atomic::AtomicUsize::new(0),
            atomic_cass: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn decode(data: &[u8], off: usize, size: rhetsim_core::mem::MemAccessSize) -> u64 {
        use rhetsim_core::mem::MemAccessSize;
        match size {
            MemAccessSize::U8 => data[off] as u64,
            MemAccessSize::U16 => u16::from_le_bytes(data[off..off + 2].try_into().unwrap()) as u64,
            MemAccessSize::U32 => u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as u64,
            MemAccessSize::U64 => u64::from_le_bytes(data[off..off + 8].try_into().unwrap()),
            MemAccessSize::U128 => unreachable!(),
        }
    }

    fn encode(data: &mut [u8], off: usize, size: rhetsim_core::mem::MemAccessSize, val: u64) {
        use rhetsim_core::mem::MemAccessSize;
        match size {
            MemAccessSize::U8 => data[off] = val as u8,
            MemAccessSize::U16 => data[off..off + 2].copy_from_slice(&(val as u16).to_le_bytes()),
            MemAccessSize::U32 => data[off..off + 4].copy_from_slice(&(val as u32).to_le_bytes()),
            MemAccessSize::U64 => data[off..off + 8].copy_from_slice(&val.to_le_bytes()),
            MemAccessSize::U128 => unreachable!(),
        }
    }
}

impl rhetsim_core::mem::MemTarget for CountingRam {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.data.lock().unwrap().len() as u64
    }
    fn read(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
    ) -> rhetsim_core::error::RhetResult<u64> {
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let data = self.data.lock().unwrap();
        let off = offset as usize;
        let n = size as usize;
        if off + n > data.len() {
            return Err(rhetsim_core::error::RhetError::AddressNotMapped(offset));
        }
        Ok(Self::decode(&data, off, size))
    }
    fn write(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        val: u64,
    ) -> rhetsim_core::error::RhetResult<()> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut data = self.data.lock().unwrap();
        let off = offset as usize;
        let n = size as usize;
        if off + n > data.len() {
            return Err(rhetsim_core::error::RhetError::AddressNotMapped(offset));
        }
        Self::encode(&mut data, off, size, val);
        Ok(())
    }
    fn atomic_rmw(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        op: rhetsim_core::mem::AtomicOp,
        src: u64,
    ) -> rhetsim_core::error::RhetResult<u64> {
        self.atomic_rmws
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut data = self.data.lock().unwrap();
        let off = offset as usize;
        let old = Self::decode(&data, off, size);
        let new = rhetsim_core::mem::apply_atomic_op(old, src, size, op);
        Self::encode(&mut data, off, size, new);
        Ok(old)
    }
    fn atomic_cas(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        expected: u64,
        new: u64,
    ) -> rhetsim_core::error::RhetResult<u64> {
        self.atomic_cass
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut data = self.data.lock().unwrap();
        let off = offset as usize;
        let old = Self::decode(&data, off, size);
        let mask = rhetsim_core::mem::access_mask(size);
        if old == (expected & mask) {
            Self::encode(&mut data, off, size, new & mask);
        }
        Ok(old)
    }
}

#[test]
fn lse_atomics_use_bus_atomic_operations_and_preserve_acquire_release() {
    let program = [
        movz(2, 0x100, 0),
        movz(0, 7, 0),
        0xF8E0_0041, // ldaddal x0, x1, [x2] (acquire+release)
        0xF940_0047, // ldr x7, [x2]
        movz(8, 200, 0),
        0xC8E7_FC48, // casal x7, x8, [x2] (acquire+release)
        wfi(),
    ];
    for jit in [false, true] {
        let target = Arc::new(CountingRam::new(4096));
        target
            .write(0x100, rhetsim_core::mem::MemAccessSize::U64, 10)
            .unwrap();
        let mut bus = rhetsim_core::bus::mem_bus::MemBus::new("counting-bus");
        bus.map(
            Arc::clone(&target) as Arc<dyn rhetsim_core::mem::MemTarget>,
            0,
            rhetsim_core::mem::MemAttrs::rw(),
            None,
        )
        .unwrap();
        let mut cpu = ArmCpu::with_bus("lse-counting", Arc::new(bus), 0);
        cpu.load_binary(&image(&program), 0);
        cpu.set_pc(0);
        if jit {
            cpu.set_jit_hot_threshold(1);
            cpu.set_jit_enabled(true);
        } else {
            cpu.set_jit_enabled(false);
        }
        target.reads.store(0, std::sync::atomic::Ordering::Relaxed);
        target.writes.store(0, std::sync::atomic::Ordering::Relaxed);
        target
            .atomic_rmws
            .store(0, std::sync::atomic::Ordering::Relaxed);
        target
            .atomic_cass
            .store(0, std::sync::atomic::Ordering::Relaxed);

        cpu.exec(100).unwrap();
        assert!(cpu.is_waiting_for_interrupt(), "jit={jit}");
        assert_eq!(cpu.reg(2), 0x100, "jit={jit}");
        assert_eq!(cpu.reg(0), 7, "ldaddal operand preserved jit={jit}");
        assert_eq!(cpu.reg(1), 10, "ldaddal old jit={jit}");
        assert_eq!(cpu.reg(7), 17, "ldr sees ldaddal jit={jit}");
        assert_eq!(
            target
                .atomic_rmws
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "LSE RMW must use the bus atomic path jit={jit}"
        );
        assert_eq!(
            target
                .atomic_cass
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "CAS must use the bus atomic path jit={jit}"
        );
        let value = target
            .read(0x100, rhetsim_core::mem::MemAccessSize::U64)
            .unwrap();
        assert_eq!(value, 200, "final memory value jit={jit}");
    }
}
