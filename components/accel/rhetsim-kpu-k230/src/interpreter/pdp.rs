//! PDP pooling and depthwise compute for the KPU interpreter.

use super::numeric::act0_quantize;
use super::*;

impl<'a> Interpreter<'a> {
    /// PDP0: max-pool (mode 2) or 3x3 depthwise convolve (mode 0) the
    /// quantized psum buffer, apply the second ACT0 scaling and store the
    /// result to the configured L2 destination.
    pub fn pdp_compute(&mut self, cfg: PdpState) -> Result<(), Fault> {
        #[derive(Clone, Copy, PartialEq)]
        enum PdpOut {
            U8,
            F16,
            I16,
        }
        let pc = self.pc;
        let mnemonic = "PU_PDP0_COMPUTE";
        let dim = || dimension_fault(pc, mnemonic);
        let to_usize = |value: u64| -> Result<usize, Fault> {
            usize::try_from(value).map_err(|_| dimension_fault(pc, mnemonic))
        };
        let act0_out = match cfg.act0_datatype {
            0 => PdpOut::U8,
            2 => PdpOut::F16,
            3 => PdpOut::I16,
            _ => {
                return Err(Fault::Unsupported {
                    pc: self.pc,
                    mnemonic: "PU_PDP0_COMPUTE[datatype]",
                })
            }
        };
        if cfg.mode != 0 && cfg.mode != 2 {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_PDP0_COMPUTE[mode]",
            });
        }
        // `in_shape` includes the fetch padding; the psum buffer itself is
        // the unpadded tensor.
        let fetch = unpack_shape(cfg.in_shape);
        let output = unpack_shape(cfg.out_shape);
        let c = u64::from(fetch.c);
        let pad_top = u64::from(cfg.pad_top);
        let pad_left = u64::from(cfg.pad_left);
        let h_in = u64::from(fetch.h)
            .saturating_sub(u64::from(cfg.pad_top))
            .saturating_sub(u64::from(cfg.pad_bottom));
        let w_in = u64::from(fetch.w)
            .saturating_sub(u64::from(cfg.pad_left))
            .saturating_sub(u64::from(cfg.pad_right));
        let h_out = u64::from(output.h);
        let w_out = u64::from(output.w);
        if c == 0 || h_in == 0 || w_in == 0 || h_out == 0 || w_out == 0 {
            return Ok(());
        }
        if [c, h_in, w_in, h_out, w_out]
            .iter()
            .any(|value| *value > MAX_TENSOR_DIM)
            || u64::from(cfg.kernel_h) > MAX_TENSOR_DIM
            || u64::from(cfg.kernel_w) > MAX_TENSOR_DIM
        {
            return Err(dim());
        }
        let psum_elements = c
            .checked_mul(h_in)
            .and_then(|value| value.checked_mul(w_in))
            .ok_or_else(dim)?;
        if u64::try_from(self.psum.len()).unwrap_or(u64::MAX) < psum_elements {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_PDP0_COMPUTE[psum]",
            });
        }
        let kernel = u64::from(cfg.kernel_h)
            .checked_mul(u64::from(cfg.kernel_w))
            .ok_or_else(dim)?;
        let ops = c
            .checked_mul(h_out)
            .and_then(|value| value.checked_mul(w_out))
            .and_then(|value| value.checked_mul(kernel))
            .ok_or_else(dim)?;
        if ops > MAX_COMPUTE_OPS {
            return Err(dim());
        }
        // Mode 0 is a depthwise 3x3 convolution: the L2 block holds one
        // `weight_oc_stride/kernel`-byte row per kernel position and the
        // row's byte `c` is the weight for channel `c`. The per-channel
        // zero points come from the DM_LOAD_W bias block.
        let row_bytes = if kernel != 0 && cfg.weight_oc_stride != 0 {
            u64::from(cfg.weight_oc_stride) / kernel
        } else {
            32
        };
        let (weights, zero_points) = if cfg.mode == 0 {
            let weights_len = kernel.checked_mul(row_bytes).ok_or_else(dim)?;
            if weights_len > MAX_TENSOR_BYTES || row_bytes > MAX_TENSOR_BYTES {
                return Err(dim());
            }
            let weights = self
                .l2_read(cfg.weights_addr, to_usize(weights_len)?)?
                .to_vec();
            let zero_points = self.l2_read(cfg.bias_addr, to_usize(c)?)?.to_vec();
            (weights, zero_points)
        } else {
            (Vec::new(), Vec::new())
        };
        let (store_c, store_row) = if cfg.store_c_stride != 0 {
            (
                u64::from(cfg.store_c_stride),
                u64::from(cfg.store_row_stride),
            )
        } else {
            (h_out.checked_mul(w_out).ok_or_else(dim)?, w_out)
        };
        let store_elements = c
            .checked_sub(1)
            .and_then(|value| value.checked_mul(store_c))
            .and_then(|value| {
                h_out
                    .checked_sub(1)
                    .and_then(|rows| rows.checked_mul(store_row))
                    .and_then(|rows| value.checked_add(rows))
            })
            .and_then(|value| value.checked_add(w_out))
            .ok_or_else(dim)?;
        let out_element = match act0_out {
            PdpOut::U8 => 1u64,
            _ => 2,
        };
        let store_bytes = store_elements.checked_mul(out_element).ok_or_else(dim)?;
        if store_bytes > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let store_len = to_usize(store_bytes)?;
        // Only the strided window is written; the remaining L2 bytes stay.
        let mut out = self.l2_read(cfg.store_addr, store_len)?.to_vec();
        for oc in 0..c {
            let oc_index = to_usize(oc)?;
            let param_offset = oc
                .checked_mul(14)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(dim)?;
            let param_addr = cfg.params_addr.checked_add(param_offset).ok_or_else(dim)?;
            let block = self.l2_read(param_addr, 14)?;
            let mut params = [0f32; 7];
            for (k, slot) in params.iter_mut().enumerate() {
                let at = k.checked_mul(2).ok_or_else(dim)?;
                let Some(chunk) = block.get(at..at + 2) else {
                    return Err(dim());
                };
                *slot = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            let weight_zp = i64::from(zero_points.get(oc_index).copied().unwrap_or(0));
            let plane = oc
                .checked_mul(h_in)
                .and_then(|value| value.checked_mul(w_in))
                .ok_or_else(dim)?;
            for oh in 0..h_out {
                for ow in 0..w_out {
                    let mut value = 0i64;
                    for kh in 0..u64::from(cfg.kernel_h) {
                        let ih = i64::try_from(
                            oh.checked_mul(u64::from(cfg.stride_h))
                                .and_then(|base| base.checked_add(kh))
                                .ok_or_else(dim)?,
                        )
                        .map_err(|_| dim())?
                            - i64::try_from(pad_top).map_err(|_| dim())?;
                        if ih < 0 || ih >= i64::try_from(h_in).map_err(|_| dim())? {
                            continue;
                        }
                        for kw in 0..u64::from(cfg.kernel_w) {
                            let iw = i64::try_from(
                                ow.checked_mul(u64::from(cfg.stride_w))
                                    .and_then(|base| base.checked_add(kw))
                                    .ok_or_else(dim)?,
                            )
                            .map_err(|_| dim())?
                                - i64::try_from(pad_left).map_err(|_| dim())?;
                            if iw < 0 || iw >= i64::try_from(w_in).map_err(|_| dim())? {
                                continue;
                            }
                            let ih = ih as u64;
                            let iw = iw as u64;
                            let at = plane
                                .checked_add(ih.checked_mul(w_in).ok_or_else(dim)?)
                                .and_then(|value| value.checked_add(iw))
                                .and_then(|value| usize::try_from(value).ok())
                                .ok_or_else(dim)?;
                            let raw = *self.psum.get(at).ok_or_else(dim)?;
                            // Unsigned fetches subtract the zero point; the
                            // padded window contributes zero.
                            let act = if cfg.if_quant == 2 {
                                i64::from((raw & 0xff) as u8 as i8)
                            } else {
                                i64::from(raw & 0xff) - i64::from(cfg.if_zero_point)
                            };
                            if cfg.mode == 2 {
                                value = value.max(act);
                            } else {
                                let pos = kh
                                    .checked_mul(u64::from(cfg.kernel_w))
                                    .and_then(|value| value.checked_add(kw))
                                    .ok_or_else(dim)?;
                                let weight_index = pos
                                    .checked_mul(row_bytes)
                                    .and_then(|value| value.checked_add(oc))
                                    .and_then(|value| usize::try_from(value).ok())
                                    .ok_or_else(dim)?;
                                let byte = weights.get(weight_index).copied().unwrap_or(0);
                                value = value.saturating_add(
                                    act.saturating_mul(i64::from(byte) - weight_zp),
                                );
                            }
                        }
                    }
                    let bits = act0_quantize(value, cfg.shift, &params);
                    let index = oc
                        .checked_mul(store_c)
                        .and_then(|value| {
                            oh.checked_mul(store_row)
                                .and_then(|offset| value.checked_add(offset))
                        })
                        .and_then(|value| value.checked_add(ow))
                        .and_then(|value| usize::try_from(value).ok())
                        .ok_or_else(dim)?;
                    match act0_out {
                        PdpOut::U8 => {
                            *out.get_mut(index).ok_or_else(dim)? =
                                f16_to_f32(bits).round_ties_even().clamp(0.0, 255.0) as u8;
                        }
                        PdpOut::F16 => {
                            let at = index.checked_mul(2).ok_or_else(dim)?;
                            let Some(chunk) = out.get_mut(at..at + 2) else {
                                return Err(dim());
                            };
                            chunk.copy_from_slice(&bits.to_le_bytes());
                        }
                        PdpOut::I16 => {
                            let quantized =
                                f16_to_f32(bits).round_ties_even().clamp(-32767.0, 32767.0) as i16;
                            let at = index.checked_mul(2).ok_or_else(dim)?;
                            let Some(chunk) = out.get_mut(at..at + 2) else {
                                return Err(dim());
                            };
                            chunk.copy_from_slice(&quantized.to_le_bytes());
                        }
                    }
                }
            }
        }
        self.l2_write(cfg.store_addr, &out)
    }
}
