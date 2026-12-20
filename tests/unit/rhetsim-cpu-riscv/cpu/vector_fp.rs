//! Vector floating-point and conversion tests.

use super::*;
use crate::helpers::*;

fn read_f32_vec(cpu: &RiscvCpu, reg: u8, lanes: u64) -> Vec<f32> {
    (0..lanes)
        .map(|i| f32::from_bits(cpu.vreg_read_elem(reg, i, 4) as u32))
        .collect()
}

#[test]
fn test_vector_fp_requires_mstatus_fs() {
    let raw = vector_alu_word(0x00, 1, 1, 2, 3); // vfadd.vv
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu); // VS on, FS still Off
    cpu.csr_mut().vtype = 0x10;
    cpu.csr_mut().vl = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_fp_arithmetic() {
    let run = |raw: u32| -> Vec<f32> {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
        write_f32_vec(&mut cpu, 3, &[4.0, 3.0, 2.0, 1.0]);
        cpu.exec(1).unwrap();
        read_f32_vec(&cpu, 11, 4)
    };
    assert_eq!(run(vector_alu_word(0x00, 1, 1, 2, 3)), vec![5.0; 4]); // vfadd.vv
    assert_eq!(
        run(vector_alu_word(0x02, 1, 1, 2, 3)),
        vec![-3.0, -1.0, 1.0, 3.0]
    ); // vfsub.vv
    assert_eq!(
        run(vector_alu_word(0x24, 1, 1, 2, 3)),
        vec![4.0, 6.0, 6.0, 4.0]
    ); // vfmul.vv
    assert_eq!(
        run(vector_alu_word(0x20, 1, 1, 2, 3)),
        vec![0.25, 2.0 / 3.0, 1.5, 4.0]
    ); // vfdiv.vv

    // .vf forms: vfrsub uses scalar - vs2, vfrdiv uses scalar / vs2.
    let mut cpu = fp32_cpu(vector_alu_word(0x27, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 10.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![9.0, 8.0, 7.0, 6.0]);

    let mut cpu = fp32_cpu(vector_alu_word(0x21, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 4.0, 5.0]);
    cpu.set_fp32(1, 20.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![20.0, 10.0, 5.0, 4.0]);
}

#[test]
fn test_vector_fp_64bit_arithmetic() {
    let raw = vector_alu_word(0x24, 1, 1, 2, 3); // vfmul.vv e64
    let mut cpu = vector_cpu(&[raw]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1 -> VLMAX 2
    cpu.csr_mut().vl = 2;
    for (i, value) in [1.5f64, -2.5].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 8, value.to_bits());
    }
    for (i, value) in [2.0f64, 4.0].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 8, value.to_bits());
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 3.0f64.to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-10.0f64).to_bits());
}

#[test]
fn test_vector_fp_minmax_nan_and_zero() {
    let canonical = u64::from(fp_math::CANONICAL_F32);
    let qnan = 0x7FC0_0000u32;
    let snan = 0x7F80_0001u32;
    let run = |raw: u32| -> (Vec<u32>, u32) {
        let mut cpu = fp32_cpu(raw);
        for (i, value) in [qnan, snan, (-0.0f32).to_bits(), 1.0f32.to_bits()]
            .iter()
            .enumerate()
        {
            cpu.vreg_write_elem(2, i as u64, 4, u64::from(*value));
        }
        for (i, value) in [2.0f32.to_bits(), 2.0f32.to_bits(), 0, qnan]
            .iter()
            .enumerate()
        {
            cpu.vreg_write_elem(3, i as u64, 4, u64::from(*value));
        }
        cpu.exec(1).unwrap();
        let lanes = (0..4)
            .map(|i| cpu.vreg_read_elem(11, i, 4) as u32)
            .collect();
        (lanes, cpu.csr().fcsr & fp_math::FFLAG_NV)
    };
    let (min, flags) = run(vector_alu_word(0x04, 1, 1, 2, 3)); // vfmin.vv
    assert_eq!(min[0], 2.0f32.to_bits());
    assert_eq!(min[1], 2.0f32.to_bits());
    assert_eq!(min[2], (-0.0f32).to_bits());
    assert_eq!(min[3], 1.0f32.to_bits());
    assert_eq!(flags, fp_math::FFLAG_NV);

    let (max, flags) = run(vector_alu_word(0x06, 1, 1, 2, 3)); // vfmax.vv
    assert_eq!(max[0], 2.0f32.to_bits());
    assert_eq!(max[1], 2.0f32.to_bits());
    assert_eq!(max[2], 0);
    assert_eq!(max[3], 1.0f32.to_bits());
    assert_eq!(flags, fp_math::FFLAG_NV);

    // Two NaNs produce the canonical NaN.
    let mut cpu = fp32_cpu(vector_alu_word(0x04, 1, 1, 2, 3));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 4, u64::from(qnan));
    cpu.vreg_write_elem(3, 0, 4, u64::from(qnan));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), canonical);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, 0);
}

#[test]
fn test_vector_fp_sgnj() {
    let run = |funct6: u32| -> Vec<u32> {
        let mut cpu = fp32_cpu(vector_alu_word(funct6, 1, 1, 2, 3));
        write_f32_vec(&mut cpu, 2, &[-2.0, 2.0, -0.0, 3.0]);
        write_f32_vec(&mut cpu, 3, &[1.0, -1.0, 1.0, -1.0]);
        cpu.exec(1).unwrap();
        (0..4)
            .map(|i| cpu.vreg_read_elem(11, i, 4) as u32)
            .collect()
    };
    assert_eq!(
        run(0x08),
        [
            2.0f32.to_bits(),
            (-2.0f32).to_bits(),
            0,
            (-3.0f32).to_bits()
        ]
    ); // vfsgnj: sign from vs1
    assert_eq!(
        run(0x09),
        [
            (-2.0f32).to_bits(),
            2.0f32.to_bits(),
            (-0.0f32).to_bits(),
            3.0f32.to_bits()
        ]
    ); // vfsgnjn
    assert_eq!(
        run(0x0A),
        [
            (-2.0f32).to_bits(),
            (-2.0f32).to_bits(),
            (-0.0f32).to_bits(),
            (-3.0f32).to_bits()
        ]
    ); // vfsgnjx
}

#[test]
fn test_vector_fp_sqrt_and_class() {
    // vfsqrt.v: sqrt(-1) yields the canonical NaN and raises NV.
    let mut cpu = fp32_cpu(vector_alu_word(0x13, 1, 1, 2, 0));
    write_f32_vec(&mut cpu, 2, &[4.0, -1.0, 0.0, -0.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(2.0f32.to_bits()));
    assert_eq!(
        cpu.vreg_read_elem(11, 1, 4),
        u64::from(fp_math::CANONICAL_F32)
    );
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), u64::from((-0.0f32).to_bits()));
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);

    // vfclass.v over each encoding class.
    let raw = vector_alu_word(0x13, 1, 1, 2, 16);
    let mut cpu = vector_cpu(&[raw]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x11; // e32, m2 -> VLMAX 8
    cpu.csr_mut().vl = 8;
    let values: [u32; 8] = [
        0,
        0x8000_0000, // +0, -0
        0x7F80_0000,
        0xFF80_0000, // +inf, -inf
        0x7F80_0001,
        0x7FC0_0000, // sNaN, qNaN
        0x0000_0001,
        0x3F80_0000, // positive subnormal, 1.0
    ];
    for (i, value) in values.iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 4, u64::from(*value));
    }
    cpu.exec(1).unwrap();
    let expected = [
        1 << 4,
        1 << 3,
        1 << 7,
        1 << 0,
        1 << 8,
        1 << 9,
        1 << 5,
        1 << 6,
    ];
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(cpu.vreg_read_elem(11, i as u64, 4), *want, "lane {i}");
    }
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, 0);
}

#[test]
fn test_vector_fp_compares() {
    let run = |raw: u32| -> (Vec<bool>, u32) {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[2.0, f32::NAN, -0.0, 3.0]);
        cpu.set_fp32(1, 2.0);
        cpu.exec(1).unwrap();
        let bits = (0..4).map(|i| cpu.vreg_mask_bit(11, i)).collect();
        (bits, cpu.csr().fcsr & fp_math::FFLAG_NV)
    };
    let (eq, flags) = run(vector_alu_word(0x18, 5, 1, 2, 1));
    assert_eq!(eq, [true, false, false, false]);
    assert_eq!(flags, 0); // quiet NaN does not raise on vmfeq
    let (ne, flags) = run(vector_alu_word(0x1C, 5, 1, 2, 1));
    assert_eq!(ne, [false, true, true, true]);
    assert_eq!(flags, 0);
    let (le, flags) = run(vector_alu_word(0x19, 5, 1, 2, 1));
    assert_eq!(le, [true, false, true, false]);
    assert_eq!(flags, fp_math::FFLAG_NV);
    let (lt, flags) = run(vector_alu_word(0x1B, 5, 1, 2, 1));
    assert_eq!(lt, [false, false, true, false]);
    assert_eq!(flags, fp_math::FFLAG_NV);
    let (gt, flags) = run(vector_alu_word(0x1D, 5, 1, 2, 1));
    assert_eq!(gt, [false, false, false, true]);
    assert_eq!(flags, fp_math::FFLAG_NV);
    let (ge, flags) = run(vector_alu_word(0x1F, 5, 1, 2, 1));
    assert_eq!(ge, [true, false, false, true]);
    assert_eq!(flags, fp_math::FFLAG_NV);

    // A signaling NaN raises invalid even for vmfeq.
    let mut cpu = fp32_cpu(vector_alu_word(0x18, 5, 1, 2, 1));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 4, u64::from(0x7F80_0001u32));
    cpu.set_fp32(1, 2.0);
    cpu.exec(1).unwrap();
    assert!(!cpu.vreg_mask_bit(11, 0));
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);
}

#[test]
fn test_vector_fp_moves_merge_and_slides() {
    // vfmv.f.s a1, v2: element 0 is NaN-boxed into the integer register.
    let mut cpu = fp32_cpu(vector_alu_word(0x10, 1, 1, 2, 0));
    cpu.csr_mut().vl = 1;
    write_f32_vec(&mut cpu, 2, &[1.5]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.reg(11), 0xFFFF_FFFF_3FC0_0000);

    // vfmv.s.f v11, f1 writes element 0 only.
    let mut cpu = fp32_cpu(vector_alu_word(0x10, 5, 1, 0, 1));
    cpu.vreg_write_elem(11, 1, 4, 0xDEAD);
    cpu.set_fp32(1, 2.5);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(2.5f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0xDEAD);

    // vfmv.v.f broadcasts, vfmerge picks by v0.
    let mut cpu = fp32_cpu(vector_alu_word(0x17, 5, 1, 0, 1));
    cpu.set_fp32(1, 2.5);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![2.5; 4]);

    let mut cpu = fp32_cpu(vector_alu_word(0x17, 5, 0, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 9.0);
    cpu.vmask_set(0, 0);
    cpu.vmask_set(0, 2);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![9.0, 2.0, 9.0, 4.0]);

    // vfslide1up/down with the scalar entering at the boundary.
    let mut cpu = fp32_cpu(vector_alu_word(0x0E, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 9.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![9.0, 1.0, 2.0, 3.0]);

    let mut cpu = fp32_cpu(vector_alu_word(0x0F, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 9.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![2.0, 3.0, 4.0, 9.0]);
}

#[test]
fn test_vector_fp_fma_operand_order() {
    // vd=5, vs2=2, scalar=3 distinguishes the madd (vd*vs1+vs2) and
    // macc (vs1*vs2+vd) families and the four sign combinations.
    let expected: [(u32, f32); 8] = [
        (0x28, 17.0),  // vfmadd:   5*3 + 2
        (0x29, -17.0), // vfnmadd: -(5*3) - 2
        (0x2A, 13.0),  // vfmsub:   5*3 - 2
        (0x2B, -13.0), // vfnmsub: -(5*3) + 2
        (0x2C, 11.0),  // vfmacc:   3*2 + 5
        (0x2D, -11.0), // vfnmacc: -(3*2) - 5
        (0x2E, 1.0),   // vfmsac:   3*2 - 5
        (0x2F, -1.0),  // vfnmsac: -(3*2) + 5
    ];
    for (funct6, want) in expected {
        let mut cpu = fp32_cpu(vector_alu_word(funct6, 5, 1, 2, 1));
        cpu.csr_mut().vl = 1;
        cpu.vreg_write_elem(11, 0, 4, u64::from(5.0f32.to_bits()));
        cpu.vreg_write_elem(2, 0, 4, u64::from(2.0f32.to_bits()));
        cpu.set_fp32(1, 3.0);
        cpu.exec(1).unwrap();
        assert_eq!(
            cpu.vreg_read_elem(11, 0, 4),
            u64::from(want.to_bits()),
            "funct6=0x{funct6:02x}"
        );
    }
}

#[test]
fn test_vector_fp_reductions() {
    let run = |raw: u32, masked: bool| -> f32 {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
        cpu.vreg_write_elem(3, 0, 4, u64::from(10.0f32.to_bits()));
        write_f32_vec(&mut cpu, 11, &[0.0; 4]);
        if masked {
            cpu.vmask_set(0, 0);
            cpu.vmask_set(0, 2);
        }
        cpu.exec(1).unwrap();
        f32::from_bits(cpu.vreg_read_elem(11, 0, 4) as u32)
    };
    assert_eq!(run(vector_alu_word(0x01, 1, 1, 2, 3), false), 20.0); // vfredusum
    assert_eq!(run(vector_alu_word(0x03, 1, 1, 2, 3), false), 20.0); // vfredosum
    assert_eq!(run(vector_alu_word(0x05, 1, 1, 2, 3), false), 1.0); // vfredmin
    assert_eq!(run(vector_alu_word(0x07, 1, 1, 2, 3), false), 10.0); // vfredmax
    assert_eq!(run(vector_alu_word(0x01, 1, 0, 2, 3), true), 14.0); // masked sum

    // vl=0 leaves vd[0] untouched.
    let raw = vector_alu_word(0x01, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vl = 0;
    cpu.vreg_write_elem(11, 0, 4, 0xDEAD_BEEF);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0xDEAD_BEEF);

    // An all-masked sum canonicalizes a NaN accumulator.
    let raw = vector_alu_word(0x01, 1, 0, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.vreg_write_elem(3, 0, 4, u64::from(0x7FC0_0000u32));
    cpu.exec(1).unwrap();
    assert_eq!(
        cpu.vreg_read_elem(11, 0, 4),
        u64::from(fp_math::CANONICAL_F32)
    );

    // Reductions cannot be restarted from a non-zero vstart.
    let raw = vector_alu_word(0x01, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_fp_reserved_encodings_trap() {
    // vfrec7.vf/vfrsqrt7 are deferred until the reciprocal tables land.
    expect_vector_trap(&[vector_alu_word(0x13, 1, 1, 2, 5)]);
    expect_vector_trap(&[vector_alu_word(0x13, 1, 1, 2, 4)]);
    // Unknown funct6 in the FP operand class.
    expect_vector_trap(&[vector_alu_word(0x14, 1, 1, 2, 0)]);
    // vfmv.f.s and vfmv.s.f are fixed unmasked forms.
    expect_vector_trap(&[vector_alu_word(0x10, 1, 0, 2, 0)]);
    expect_vector_trap(&[vector_alu_word(0x17, 5, 1, 2, 1)]);

    // FP16 is outside the profile: a legal vfadd encoding still traps
    // at SEW=16 (and at SEW=8) once FS is on.
    for vtype in [0u64, 0x08] {
        let raw = vector_alu_word(0x00, 1, 1, 2, 3);
        let mut cpu = fp32_cpu(raw);
        cpu.csr_mut().vtype = vtype;
        cpu.csr_mut().vl = 0;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "vtype={vtype}");
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }
}

fn write_f64_vec(cpu: &mut RiscvCpu, reg: u8, values: &[f64]) {
    for (i, value) in values.iter().enumerate() {
        cpu.vreg_write_elem(reg, i as u64, 8, value.to_bits());
    }
}

fn read_f64_vec(cpu: &RiscvCpu, reg: u8, lanes: u64) -> Vec<f64> {
    (0..lanes)
        .map(|i| f64::from_bits(cpu.vreg_read_elem(reg, i, 8)))
        .collect()
}

#[test]
fn test_vector_fp_convert_same_width() {
    // vfcvt.x.f.v (selector 1) with RNE and saturation.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 1));
    cpu.csr_mut().vl = 4;
    write_f32_vec(&mut cpu, 2, &[2.5, -2.5, f32::NAN, 3.0e9]);
    cpu.exec(1).unwrap();
    let expect = [
        (2i64) as u64,
        u64::from((-2i32) as u32),
        i32::MAX as u64,
        i32::MAX as u64,
    ];
    for (i, want) in expect.iter().enumerate() {
        assert_eq!(cpu.vreg_read_elem(11, i as u64, 4), *want, "lane {i}");
    }
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);

    // vfcvt.xu.f.v: a negative fraction that rounds to -0 is inexact,
    // not invalid; -1.5 rounds to -2 and saturates.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 0));
    cpu.csr_mut().vl = 3;
    write_f32_vec(&mut cpu, 2, &[-0.5, -1.5, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 4);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);

    // vfcvt.rtz.x.f.v truncates toward zero.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 7));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[2.9, -2.9]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from((-2i32) as u32));

    // vfcvt.f.x.v / vfcvt.f.xu.v.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 4, (-3i64) as u64);
    cpu.vreg_write_elem(2, 1, 4, 7);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from((-3.0f32).to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from(7.0f32.to_bits()));

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 2));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 4, u64::from(u32::MAX));
    cpu.exec(1).unwrap();
    assert_eq!(
        cpu.vreg_read_elem(11, 0, 4),
        u64::from(4_294_967_296.0f32.to_bits())
    );
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);

    // 64-bit conversions: i64 max -> f64 is imprecise by one.
    let mut cpu = vector_cpu(&[vector_alu_word(0x12, 1, 1, 2, 3)]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, i64::MAX as u64);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 2f64.powi(63).to_bits());
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);
}

#[test]
fn test_vector_fp_widening_conversions() {
    // vfwcvt.f.f.v: f32 -> f64, canonical NaNs and sNaN invalid.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 12));
    cpu.csr_mut().vl = 4;
    write_f32_vec(
        &mut cpu,
        2,
        &[1.5, -2.25, f32::NAN, f32::from_bits(0x7F80_0001)],
    );
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 1.5f64.to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-2.25f64).to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 2, 8), fp_math::CANONICAL_F64);
    assert_eq!(cpu.vreg_read_elem(11, 3, 8), fp_math::CANONICAL_F64);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);

    // vfwcvt.f.x.v: i32 -> f64.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 11));
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 4, (-3i64) as u64);
    cpu.vreg_write_elem(2, 1, 4, 7);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), (-3.0f64).to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), 7.0f64.to_bits());

    // vfwcvt.x.f.v: f32 -> i64 with RNE, and the .rtz variant.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 9));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[2.5, -2.5]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-2i64) as u64);

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 15));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[2.9, -2.9]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-2i64) as u64);

    // vfncvt.f.f.v honors the dynamic rounding mode; .rod ignores it.
    let inexact = 0x3FF0_0000_3000_0000u64; // 1 + 3*2^-24
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 20));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, inexact);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F80_0002);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 20));
    cpu.csr_mut().vl = 1;
    cpu.csr_mut().fcsr = 1 << 5; // frm = RTZ
    cpu.vreg_write_elem(2, 0, 8, inexact);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F80_0001);

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 21));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, inexact);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F80_0001);

    // vfncvt.x.f.v: f64 -> i32; vfncvt.f.x.v: i64 -> f32.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 17));
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 8, 2.5f64.to_bits());
    cpu.vreg_write_elem(2, 1, 8, (-2.5f64).to_bits());
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from((-2i32) as u32));

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 19));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 16_777_217);
    cpu.exec(1).unwrap();
    assert_eq!(
        cpu.vreg_read_elem(11, 0, 4),
        u64::from(16_777_216.0f32.to_bits())
    );
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);
}

#[test]
fn test_vector_fp_widening_arithmetic() {
    // vfwadd.vv: f32 + f32 from vs2/vs1, f64 in vd.
    let mut cpu = fp32_cpu(vector_alu_word(0x30, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![4.0, 6.0]);

    // vfwadd.vf: the scalar is a widened f32.
    let mut cpu = fp32_cpu(vector_alu_word(0x30, 5, 1, 2, 1));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0]);
    cpu.set_fp32(1, 0.5);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![1.5, 2.5]);

    // vfwadd.wv: vs2 is already f64, vs1 is widened.
    let mut cpu = fp32_cpu(vector_alu_word(0x34, 1, 1, 2, 5));
    cpu.csr_mut().vl = 2;
    write_f64_vec(&mut cpu, 2, &[1.5, 2.5]);
    write_f32_vec(&mut cpu, 5, &[0.25, 0.5]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![1.75, 3.0]);

    // vfwsub.vv and vfwmul.vv.
    let mut cpu = fp32_cpu(vector_alu_word(0x32, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![-2.0, -2.0]);

    let mut cpu = fp32_cpu(vector_alu_word(0x38, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.5, -2.0]);
    write_f32_vec(&mut cpu, 3, &[2.0, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![3.0, -8.0]);

    // vfwmacc.vv: vd = vs1*vs2 + vd, with the product exact in f64.
    let mut cpu = fp32_cpu(vector_alu_word(0x3C, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f64_vec(&mut cpu, 11, &[5.0, -1.0]);
    write_f32_vec(&mut cpu, 2, &[2.0, 2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0, 3.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![11.0, 5.0]);

    // vfwmsac.vv / vfwnmsac.vv sign forms.
    let mut cpu = fp32_cpu(vector_alu_word(0x3E, 1, 1, 2, 3));
    cpu.csr_mut().vl = 1;
    write_f64_vec(&mut cpu, 11, &[5.0]);
    write_f32_vec(&mut cpu, 2, &[2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 1.0f64.to_bits());

    let mut cpu = fp32_cpu(vector_alu_word(0x3F, 1, 1, 2, 3));
    cpu.csr_mut().vl = 1;
    write_f64_vec(&mut cpu, 11, &[5.0]);
    write_f32_vec(&mut cpu, 2, &[2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), (-1.0f64).to_bits());

    // vfwredusum: acc is vs1[0] at 64 bits, lanes widened from f32.
    let mut cpu = fp32_cpu(vector_alu_word(0x31, 1, 1, 2, 3));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.vreg_write_elem(3, 0, 8, 10.0f64.to_bits());
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 20.0f64.to_bits());
}

#[test]
fn test_vector_fp_reciprocal_estimates() {
    // vfrec7.v with 1.0, 2.0, -2.0 and +0.
    let mut cpu = fp32_cpu(vector_alu_word(0x13, 1, 1, 2, 4));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, -2.0, 0.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F7F_0000);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0x3EFF_0000);
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 0xBEFF_0000);
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), 0x7F80_0000);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_DZ, fp_math::FFLAG_DZ);

    // vfrsqrt7.v with 1.0, 4.0, -1.0 and +0.
    let mut cpu = fp32_cpu(vector_alu_word(0x13, 1, 1, 2, 5));
    write_f32_vec(&mut cpu, 2, &[1.0, 4.0, -1.0, 0.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F7F_0000);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0x3EFF_0000);
    assert_eq!(
        cpu.vreg_read_elem(11, 2, 4),
        u64::from(fp_math::CANONICAL_F32)
    );
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), 0x7F80_0000);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_DZ, fp_math::FFLAG_DZ);

    // e64 vfrec7.
    let mut cpu = vector_cpu(&[vector_alu_word(0x13, 1, 1, 2, 4)]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 1.0f64.to_bits());
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0x3FEF_E000_0000_0000);
}

#[test]
fn test_vector_fp_conversion_reserved_forms() {
    // Selectors 4/5 are not conversions and selector 13 is bf16.
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 4)]);
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 5)]);
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 13)]);
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 24)]);

    // Widening/narrowing needs SEW=32: e16 and e64 are reserved.
    for vtype in [0x08u64, 0x18] {
        let raw = vector_alu_word(0x12, 1, 1, 2, 12);
        let mut cpu = fp32_cpu(raw);
        cpu.csr_mut().vtype = vtype;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "vtype={vtype}");
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }

    // EMUL must stay <= 8: e32/m8 widening would need EMUL=16.
    let raw = vector_alu_word(0x12, 1, 1, 2, 12);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vtype = 0x13; // e32, m8
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Widening arithmetic is likewise reserved at SEW=64.
    let raw = vector_alu_word(0x30, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // The wide reductions cannot restart from vstart != 0.
    let raw = vector_alu_word(0x31, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}
