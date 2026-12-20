use rhetsim_cpu_riscv::frontend::fp_math::*;

#[test]
fn nan_boxing() {
    assert_eq!(single_bits(0xFFFF_FFFF_7FC0_0000), 0x7FC0_0000);
    assert_eq!(single_bits(0x7FFF_FFFF_1234_5678), CANONICAL_F32);
}

#[test]
fn fcvt_to_int_rounding_and_flags() {
    assert_eq!(fcvt_to_int(-1.1, 0, 1, 0), ((-1i64) as u64, FFLAG_NX));
    assert_eq!(fcvt_to_int(-1.0, 0, 1, 0), ((-1i64) as u64, 0));
    assert_eq!(fcvt_to_int(-0.9, 1, 1, 0), (0, FFLAG_NX));
    assert_eq!(fcvt_to_int(3.0e9, 0, 1, 0), (i32::MAX as u64, FFLAG_NV));
    assert_eq!(
        fcvt_to_int(5.0e9, 1, 1, 0),
        (((u32::MAX as i32) as i64) as u64, FFLAG_NV)
    );
    assert_eq!(
        fcvt_to_int(f64::NAN, 0, 1, 0),
        ((i32::MAX as i64) as u64, FFLAG_NV)
    );
    assert_eq!(
        fcvt_to_int(f64::INFINITY, 2, 1, 0),
        (i64::MAX as u64, FFLAG_NV)
    );
}

#[test]
fn fcvt_wu_mid_range() {
    let value = 3.0e9f32 as f64;
    let (bits, flags) = fcvt_to_int(value, 1, 1, 0);
    assert_eq!(bits, 0xFFFF_FFFF_B2D0_5E00);
    assert_eq!(flags, 0);
}

#[test]
fn fcvt_from_int_width_rounding() {
    // 2^24 + 1 is the first 32-bit integer not representable in f32.
    assert_eq!(
        fcvt_from_int_width(16_777_217, 32, false, false, 0, 0),
        (0x4B80_0000, FFLAG_NX)
    );
    assert_eq!(
        fcvt_from_int_width(16_777_217, 32, false, false, 1, 0),
        (0x4B80_0000, FFLAG_NX)
    );
    assert_eq!(
        fcvt_from_int_width(16_777_217, 32, false, false, 3, 0),
        (0x4B80_0001, FFLAG_NX)
    );
    assert_eq!(
        fcvt_from_int_width(16_777_217, 32, false, false, 4, 0),
        (0x4B80_0001, FFLAG_NX)
    );
    // Signed source with the same magnitude.
    assert_eq!(
        fcvt_from_int_width((-16_777_217i64) as u64, 32, true, false, 0, 0),
        (0xCB80_0000, FFLAG_NX)
    );
    // Unsigned 64-bit max: RNE and RUP round to 2^64, RTZ stays below.
    assert_eq!(
        fcvt_from_int_width(u64::MAX, 64, false, true, 0, 0),
        (0x43F0_0000_0000_0000, FFLAG_NX)
    );
    assert_eq!(
        fcvt_from_int_width(u64::MAX, 64, false, true, 1, 0),
        (0x43EF_FFFF_FFFF_FFFF, FFLAG_NX)
    );
    assert_eq!(
        fcvt_from_int_width(u64::MAX, 64, false, true, 3, 0),
        (0x43F0_0000_0000_0000, FFLAG_NX)
    );
    // Exact conversions.
    assert_eq!(
        fcvt_from_int_width(1u64 << 63, 64, false, true, 0, 0),
        (0x43E0_0000_0000_0000, 0)
    );
    assert_eq!(
        fcvt_from_int_width(i64::MIN as u64, 64, true, true, 0, 0),
        (0xC3E0_0000_0000_0000, 0)
    );
    assert_eq!(
        fcvt_from_int_width(u64::MAX, 64, false, false, 0, 0),
        (0x5F80_0000, FFLAG_NX)
    );
}

#[test]
fn fcvt_to_int_width_rounding() {
    assert_eq!(fcvt_to_int_width(2.5, 32, true, 0, 0), (2, FFLAG_NX));
    assert_eq!(fcvt_to_int_width(2.5, 32, true, 1, 0), (2, FFLAG_NX));
    assert_eq!(fcvt_to_int_width(2.5, 32, true, 3, 0), (3, FFLAG_NX));
    assert_eq!(fcvt_to_int_width(2.5, 32, true, 4, 0), (3, FFLAG_NX));
    assert_eq!(
        fcvt_to_int_width(-2.5, 32, true, 0, 0),
        ((-2i64) as u64, FFLAG_NX)
    );
    assert_eq!(
        fcvt_to_int_width(-2.5, 32, true, 2, 0),
        ((-3i64) as u64, FFLAG_NX)
    );
    // Saturation and NaN.
    assert_eq!(
        fcvt_to_int_width(2_147_483_648.0, 32, true, 0, 0),
        (i32::MAX as u64, FFLAG_NV)
    );
    assert_eq!(
        fcvt_to_int_width(-2_147_483_649.0, 32, true, 0, 0),
        (((i32::MIN as i64) as u64), FFLAG_NV)
    );
    assert_eq!(
        fcvt_to_int_width(4_294_967_296.0, 32, false, 0, 0),
        (u32::MAX as u64, FFLAG_NV)
    );
    assert_eq!(
        fcvt_to_int_width(f64::NAN, 32, true, 0, 0),
        (i32::MAX as u64, FFLAG_NV)
    );
    assert_eq!(
        fcvt_to_int_width(f64::INFINITY, 64, false, 0, 0),
        (u64::MAX, FFLAG_NV)
    );
    // Negative values that truncate to zero are inexact, not invalid.
    assert_eq!(fcvt_to_int_width(-0.9, 32, false, 1, 0), (0, FFLAG_NX));
    assert_eq!(fcvt_to_int_width(-0.9, 32, false, 0, 0), (0, FFLAG_NV));
}

#[test]
fn f64_to_f32_round_modes() {
    let inexact = 0x3FF0_0000_3000_0000u64; // 1 + 3*2^-24
    assert_eq!(f64_to_f32_round(inexact, 0), (0x3F80_0002, FFLAG_NX));
    assert_eq!(f64_to_f32_round(inexact, 1), (0x3F80_0001, FFLAG_NX));
    assert_eq!(f64_to_f32_round(inexact, 2), (0x3F80_0001, FFLAG_NX));
    assert_eq!(f64_to_f32_round(inexact, 3), (0x3F80_0002, FFLAG_NX));
    assert_eq!(f64_to_f32_round(inexact, 4), (0x3F80_0002, FFLAG_NX));
    assert_eq!(f64_to_f32_round(inexact, 5), (0x3F80_0001, FFLAG_NX));
    // Exact, subnormal exact, and subnormal rounding.
    assert_eq!(f64_to_f32_round(0x3FF0_0000_0000_0000, 0), (0x3F80_0000, 0));
    assert_eq!(f64_to_f32_round(0x36A0_0000_0000_0000, 0), (0x0000_0001, 0));
    let half_subnormal = 0x36A8_0000_0000_0000u64; // 1.5 * 2^-149
    assert_eq!(
        f64_to_f32_round(half_subnormal, 0),
        (0x0000_0002, FFLAG_NX | FFLAG_UF)
    );
    assert_eq!(
        f64_to_f32_round(half_subnormal, 1),
        (0x0000_0001, FFLAG_NX | FFLAG_UF)
    );
    assert_eq!(
        f64_to_f32_round(half_subnormal, 5),
        (0x0000_0001, FFLAG_NX | FFLAG_UF)
    );
    // Overflow: infinity or the maximum finite value by mode.
    let big = 0x47F0_74F8_C4D3_CD7Bu64; // 3.5e38
    assert_eq!(f64_to_f32_round(big, 0), (0x7F80_0000, FFLAG_OF | FFLAG_NX));
    assert_eq!(f64_to_f32_round(big, 1), (0x7F7F_FFFF, FFLAG_OF | FFLAG_NX));
    assert_eq!(f64_to_f32_round(big, 2), (0x7F7F_FFFF, FFLAG_OF | FFLAG_NX));
    assert_eq!(f64_to_f32_round(big, 5), (0x7F7F_FFFF, FFLAG_OF | FFLAG_NX));
    let very_negative = 0xC7F0_74F8_C4D3_CD7Bu64;
    assert_eq!(
        f64_to_f32_round(very_negative, 2),
        (0xFF80_0000, FFLAG_OF | FFLAG_NX)
    );
    // NaNs canonicalize; only a signaling NaN raises invalid.
    assert_eq!(
        f64_to_f32_round(0x7FF8_0000_0000_0000, 0),
        (CANONICAL_F32, 0)
    );
    assert_eq!(
        f64_to_f32_round(0x7FF0_0000_0000_0001, 0),
        (CANONICAL_F32, FFLAG_NV)
    );
}

#[test]
fn f32_to_f64_widening() {
    assert_eq!(f32_to_f64_bits(0x3F80_0000), (0x3FF0_0000_0000_0000, 0));
    assert_eq!(f32_to_f64_bits(CANONICAL_F32), (CANONICAL_F64, 0));
    assert_eq!(f32_to_f64_bits(0x7F80_0001), (CANONICAL_F64, FFLAG_NV));
}

#[test]
fn reciprocal_estimates() {
    // f32: 1/x and 1/sqrt(x) with the 7-bit table.
    assert_eq!(recip7_f32(0x3F80_0000, 0), (0x3F7F_0000, 0)); // 1.0 -> ~1.0
    assert_eq!(recip7_f32(0x4000_0000, 0), (0x3EFF_0000, 0)); // 2.0 -> ~0.5
    assert_eq!(recip7_f32(0x4040_0000, 0), (0x3EAA_0000, 0)); // 3.0
    assert_eq!(recip7_f32(0xC000_0000, 0), (0xBEFF_0000, 0)); // -2.0
    assert_eq!(recip7_f32(0x7F80_0000, 0), (0, 0)); // +inf -> +0
    assert_eq!(recip7_f32(0xFF80_0000, 0), (0x8000_0000, 0)); // -inf -> -0
    assert_eq!(recip7_f32(0x0000_0000, 0), (0x7F80_0000, FFLAG_DZ));
    assert_eq!(recip7_f32(0x8000_0000, 0), (0xFF80_0000, FFLAG_DZ));
    assert_eq!(recip7_f32(0x7FC0_0000, 0), (CANONICAL_F32, 0));
    assert_eq!(recip7_f32(0x7F80_0001, 0), (CANONICAL_F32, FFLAG_NV));
    assert_eq!(
        recip7_f32(0x0000_0001, 0),
        (0x7F80_0000, FFLAG_NX | FFLAG_OF)
    );

    assert_eq!(rsqrt7_f32(0x3F80_0000, 0), (0x3F7F_0000, 0)); // 1.0 -> ~1.0
    assert_eq!(rsqrt7_f32(0x4080_0000, 0), (0x3EFF_0000, 0)); // 4.0 -> ~0.5
    assert_eq!(rsqrt7_f32(0x4000_0000, 0), (0x3F34_0000, 0)); // 2.0
    assert_eq!(rsqrt7_f32(0x7F80_0000, 0), (0, 0)); // +inf -> +0
    assert_eq!(rsqrt7_f32(0xFF80_0000, 0), (CANONICAL_F32, FFLAG_NV));
    assert_eq!(rsqrt7_f32(0xBF80_0000, 0), (CANONICAL_F32, FFLAG_NV));
    assert_eq!(rsqrt7_f32(0x0000_0000, 0), (0x7F80_0000, FFLAG_DZ));
    assert_eq!(rsqrt7_f32(0x8000_0000, 0), (0xFF80_0000, FFLAG_DZ));
    assert_eq!(rsqrt7_f32(0x7F80_0001, 0), (CANONICAL_F32, FFLAG_NV));

    // f64 variants share the table and special-case rules.
    assert_eq!(
        recip7_f64(0x3FF0_0000_0000_0000, 0),
        (0x3FEF_E000_0000_0000, 0)
    );
    assert_eq!(
        recip7_f64(0xC010_0000_0000_0000, 0),
        (0xBFCF_E000_0000_0000, 0)
    );
    assert_eq!(
        rsqrt7_f64(0x4010_0000_0000_0000, 0),
        (0x3FDF_E000_0000_0000, 0)
    );
    assert_eq!(recip7_f64(0x7FF0_0000_0000_0000, 0), (0, 0));
}

#[test]
fn canonical_nan_conversions() {
    // 0x7ffcffffffff8004 is a quiet NaN: canonicalized without NV.
    let (bits, flags) = fcvt_fmt(0x7FFC_FFFF_FFFF_8004, true, false, 0, 0);
    assert_eq!(bits, nan_box(CANONICAL_F32));
    assert_eq!(flags, 0);
    // A signaling NaN reports invalid while converting to canonical.
    let (bits, flags) = fcvt_fmt(0x7FF0_0000_0000_0001, true, false, 0, 0);
    assert_eq!(bits, nan_box(CANONICAL_F32));
    assert_eq!(flags, FFLAG_NV);
    let (bits, flags) = fcvt_fmt(nan_box(CANONICAL_F32), false, true, 0, 0);
    assert_eq!(bits, CANONICAL_F64);
    assert_eq!(flags, 0);
}
