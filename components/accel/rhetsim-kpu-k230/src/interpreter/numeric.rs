//! IEEE half-precision conversion and ACT0 requantization helpers.

/// IEEE binary32 to binary16 with round-to-nearest-even; NaNs become
/// `0x7e00` (quiet), matching the vendor C-model.
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x7f_ffff;
    if exp == 0xff {
        return sign | if mant != 0 { 0x7e00 } else { 0x7c00 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 0x1f {
        return sign | 0x7c00;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let mant = mant | 0x80_0000;
        let shift = (14 - new_exp) as u32;
        let half = (mant >> shift) as u16;
        let rem = mant & ((1 << shift) - 1);
        let halfway = 1u32 << (shift - 1);
        let round = rem > halfway || (rem == halfway && (half & 1) == 1);
        return sign | (half + u16::from(round));
    }
    let mut half_exp = new_exp as u32;
    let mut half_mant = mant >> 13;
    let rem = mant & 0x1fff;
    let round = rem > 0x1000 || (rem == 0x1000 && (half_mant & 1) == 1);
    if round {
        half_mant += 1;
        if half_mant == 0x400 {
            half_mant = 0;
            half_exp += 1;
            if half_exp >= 0x1f {
                return sign | 0x7c00;
            }
        }
    }
    sign | ((half_exp as u16) << 10) | half_mant as u16
}

/// IEEE binary16 to binary32.
pub fn f16_to_f32(value: u16) -> f32 {
    let sign = u32::from(value & 0x8000) << 16;
    let exp = u32::from((value >> 10) & 0x1f);
    let mant = u32::from(value & 0x3ff);
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            // Normalize the subnormal.
            let mut exp = 127 - 15 + 1;
            let mut mant = mant;
            while mant & 0x400 == 0 {
                mant <<= 1;
                exp -= 1;
            }
            sign | ((exp as u32) << 23) | ((mant & 0x3ff) << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

/// Convert f32 to f16 truncating toward zero (the ACT0 accumulator path in
/// the vendor C-model truncates the mantissa instead of rounding).
fn f32_to_f16_trunc(value: f32) -> u16 {
    let half = f32_to_f16(value);
    let back = f16_to_f32(half);
    let rounded_away = if value >= 0.0 {
        back > value
    } else {
        back < value
    };
    if rounded_away {
        let magnitude = half & 0x7fff;
        let stepped = if magnitude == 0x7c00 {
            0x7bff
        } else {
            magnitude.saturating_sub(1)
        };
        (half & 0x8000) | stepped
    } else {
        half
    }
}

/// ACT0 requantization used by the PU/DM store path and PDP0.
///
/// The integer accumulator is converted to fp16 with the configured right
/// shift folded into the exponent (truncating toward zero). The piecewise
/// linear segment is selected by the threshold (segment 0 below it), the
/// slope multiply and intercept add are fp16 round-to-nearest-even
/// operations, and the result is clamped to `[params[4], params[5]]`.
pub(super) fn act0_quantize(acc: i64, shift: u32, params: &[f32; 7]) -> u16 {
    let scaled = (acc as f32) * 2f32.powi(-(shift as i32));
    let x = f16_to_f32(f32_to_f16_trunc(scaled));
    let (slope, intercept) = if x < params[6] {
        (params[0], params[2])
    } else {
        (params[1], params[3])
    };
    let product = f32_to_f16(x * slope);
    let sum = f32_to_f16(f16_to_f32(product) + intercept);
    let mut value = f16_to_f32(sum);
    if value < params[4] {
        value = params[4];
    }
    if value > params[5] {
        value = params[5];
    }
    f32_to_f16(value)
}
