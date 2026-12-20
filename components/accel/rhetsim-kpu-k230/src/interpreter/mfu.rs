//! MFU dequantization and ACT1 compute for the KPU interpreter.

use super::*;

impl<'a> Interpreter<'a> {
    /// Dequantize one MFU source element to f32: fp16 sources pass through,
    /// integer sources are converted to fp16, scaled by 2^-shift and the
    /// per-instruction fp16 scale.
    fn mfu_dequantize(
        &self,
        base: u32,
        index: u32,
        deq_type: u8,
        scale: f32,
        shift: i32,
        element: u32,
    ) -> Result<f32, Fault> {
        let dim = || dimension_fault(self.pc, "MFU_ACT1_COMPUTE");
        match deq_type {
            0 => {
                let at = index
                    .checked_mul(2)
                    .and_then(|offset| base.checked_add(offset))
                    .ok_or_else(dim)?;
                let xb = self.l2_read(at, 2)?;
                Ok(f16_to_f32(u16::from_le_bytes([xb[0], xb[1]])))
            }
            _ => {
                let at = index
                    .checked_mul(element)
                    .and_then(|offset| base.checked_add(offset))
                    .ok_or_else(dim)?;
                let raw = self.l2_read(at, element as usize)?;
                let value = match deq_type {
                    1 => i64::from(raw[0]),
                    2 => i64::from(raw[0] as i8),
                    _ => i64::from(i16::from_le_bytes([raw[0], raw[1]])),
                };
                let rounded = f32_to_f16(value as f32);
                let unscaled = if shift == 0 {
                    rounded
                } else {
                    f32_to_f16(f16_to_f32(rounded) * 2f32.powi(-shift))
                };
                Ok(f16_to_f32(f32_to_f16(f16_to_f32(unscaled) * scale)))
            }
        }
    }

    /// MFU_ACT1_COMPUTE: per-channel piecewise-linear activation followed by
    /// u8 quantization.  This models the `add`/`is_by_channel` configuration
    /// emitted for quantized activations; other modes fault as unsupported.
    pub(super) fn mfu_act1_compute(
        &mut self,
        dst: u32,
        src: u32,
        src2: u32,
        arg: u32,
        cfg: MfuAct1Config,
    ) -> Result<(), Fault> {
        let reason = if cfg.funct4 != 0 {
            "MFU_ACT1_COMPUTE[mul]"
        } else if cfg.deq_type[0] > 3 || cfg.quant_type > 3 {
            "MFU_ACT1_COMPUTE[datatype]"
        } else if !cfg.is_by_channel {
            "MFU_ACT1_COMPUTE[scalar]"
        } else if cfg.is_16_segments {
            "MFU_ACT1_COMPUTE[seg16]"
        } else {
            ""
        };
        if !reason.is_empty() {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: reason,
            });
        }
        let pc = self.pc;
        let dim = || dimension_fault(pc, "MFU_ACT1_COMPUTE");
        let shape = unpack_shape(cfg.dest_shape);
        let shape_dims = [shape.n, shape.c, shape.h, shape.w];
        if shape_dims
            .iter()
            .any(|value| u64::from(*value) > MAX_TENSOR_DIM)
        {
            return Err(dim());
        }
        let len = if cfg.dest_len != 0 {
            u64::from(cfg.dest_len)
        } else {
            u64::from(shape.n)
                .checked_mul(u64::from(shape.c))
                .and_then(|value| value.checked_mul(u64::from(shape.h)))
                .and_then(|value| value.checked_mul(u64::from(shape.w)))
                .ok_or_else(dim)?
        };
        if len == 0 {
            return Ok(());
        }
        let plane = u64::from(shape.h)
            .checked_mul(u64::from(shape.w))
            .ok_or_else(dim)?;
        if plane == 0 {
            return Err(dim());
        }
        let channels = if shape.c > 1 { u64::from(shape.c) } else { 1 };
        // The unit may expand its source to the destination by repeating
        // elements horizontally and rows vertically.
        let source = unpack_shape(cfg.src_shape);
        let right_repeats = u64::from(cfg.right_repeats.max(1));
        let slice_repeats = u64::from(cfg.slice_repeats.max(1));
        let source_index = |i: u64| -> u64 {
            if source.h == 0 || source.w == 0 || shape.w == 0 {
                return i;
            }
            let src_plane = u64::from(source.h) * u64::from(source.w);
            let channel = i / plane;
            let rem = i % plane;
            let oh = rem / u64::from(shape.w);
            let ow = rem % u64::from(shape.w);
            channel * src_plane + (oh / slice_repeats) * u64::from(source.w) + ow / right_repeats
        };
        let shift = cfg.quant_shift as i32;
        let deq_type = cfg.deq_type[0];
        let deq_scale = f16_to_f32(cfg.deq_scale[0]);
        let deq_shift = cfg.deq_shift[0] as i32;
        // A non-zero second source address adds a second dequantized tensor
        // elementwise (the vendor's fused add path).
        let has_src2 = src2 != 0;
        let deq2_type = cfg.deq_type[1];
        let deq2_scale = f16_to_f32(cfg.deq_scale[1]);
        let deq2_shift = cfg.deq_shift[1] as i32;
        let src2_element = if deq2_type == 0 || deq2_type == 3 {
            2u32
        } else {
            1
        };
        let src_element = if deq_type == 0 || deq_type == 3 {
            2u32
        } else {
            1
        };
        // quant 0 stores fp16 bits, quant 3 stores i16, 1/2 store u8/i8.
        let out_element = if cfg.quant_type <= 2 && cfg.quant_type >= 1 {
            1usize
        } else {
            2
        };
        let out_len = len.checked_mul(out_element as u64).ok_or_else(dim)?;
        if out_len > L2_BANK_SIZE as u64 {
            return Err(dim());
        }
        let out_len = usize::try_from(out_len).map_err(|_| dim())?;
        let mut out = Vec::new();
        out.try_reserve_exact(out_len).map_err(|_| dim())?;
        out.resize(out_len, 0u8);
        for i in 0..len {
            let i_usize = usize::try_from(i).map_err(|_| dim())?;
            let channel = if shape.c > 1 {
                (i / plane) % channels
            } else {
                0
            };
            let channel_offset = channel
                .checked_mul(14)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(dim)?;
            let block_addr = arg.checked_add(channel_offset).ok_or_else(dim)?;
            let block = self.l2_read(block_addr, 14)?;
            let mut params = [0f32; 7];
            for (k, slot) in params.iter_mut().enumerate() {
                let at = k.checked_mul(2).ok_or_else(dim)?;
                let Some(chunk) = block.get(at..at + 2) else {
                    return Err(dim());
                };
                *slot = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            // Dequantize the source element to fp16. Integer sources are
            // converted with a single fp16 rounding, scaled by 2^-shift and
            // the per-instruction scale, mirroring MFU::dequant_new.
            let src_at = u32::try_from(source_index(i)).map_err(|_| dim())?;
            let x =
                self.mfu_dequantize(src, src_at, deq_type, deq_scale, deq_shift, src_element)?;
            let x = if has_src2 {
                let second = self.mfu_dequantize(
                    src2,
                    src_at,
                    deq2_type,
                    deq2_scale,
                    deq2_shift,
                    src2_element,
                )?;
                f16_to_f32(f32_to_f16(x + second))
            } else {
                x
            };
            let (slope, intercept) = if x >= params[0] {
                (params[2], params[4])
            } else {
                (params[1], params[3])
            };
            // Each fp16 operation rounds back to fp16, mirroring the C-model.
            let prod = f32_to_f16(x * slope);
            let scaled = if shift == 0 {
                prod
            } else {
                f32_to_f16(f16_to_f32(prod) * 2f32.powi(shift))
            };
            let mut y = f16_to_f32(f32_to_f16(f16_to_f32(scaled) + intercept));
            if y < params[5] {
                y = params[5];
            } else if y > params[6] {
                y = params[6];
            }
            let bits = f32_to_f16(y);
            match cfg.quant_type {
                1 => {
                    let rounded = if y.is_nan() { 0.0 } else { y.round_ties_even() };
                    *out.get_mut(i_usize).ok_or_else(dim)? = rounded.clamp(0.0, 255.0) as u8;
                }
                2 => {
                    let rounded = if y.is_nan() { 0.0 } else { y.round_ties_even() };
                    *out.get_mut(i_usize).ok_or_else(dim)? =
                        rounded.clamp(-127.0, 127.0) as i8 as u8;
                }
                0 => {
                    let at = i_usize.checked_mul(2).ok_or_else(dim)?;
                    let Some(slot) = out.get_mut(at..at + 2) else {
                        return Err(dim());
                    };
                    slot.copy_from_slice(&bits.to_le_bytes());
                }
                _ => {
                    let rounded = if y.is_nan() { 0.0 } else { y.round_ties_even() };
                    let quantized = rounded.clamp(-32767.0, 32767.0) as i16;
                    let at = i_usize.checked_mul(2).ok_or_else(dim)?;
                    let Some(slot) = out.get_mut(at..at + 2) else {
                        return Err(dim());
                    };
                    slot.copy_from_slice(&quantized.to_le_bytes());
                }
            }
        }
        self.l2_write(dst, &out)
    }
}
