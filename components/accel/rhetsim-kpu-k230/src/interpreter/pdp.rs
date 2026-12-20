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
        let c = fetch.c;
        let pad_top = cfg.pad_top;
        let pad_left = cfg.pad_left;
        let h_in = fetch
            .h
            .saturating_sub(cfg.pad_top)
            .saturating_sub(cfg.pad_bottom);
        let w_in = fetch
            .w
            .saturating_sub(cfg.pad_left)
            .saturating_sub(cfg.pad_right);
        let h_out = output.h;
        let w_out = output.w;
        if c == 0 || h_in == 0 || w_in == 0 || h_out == 0 || w_out == 0 {
            return Ok(());
        }
        if self.psum.len() < (c * h_in * w_in) as usize {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_PDP0_COMPUTE[psum]",
            });
        }
        let kernel = cfg.kernel_h * cfg.kernel_w;
        // Mode 0 is a depthwise 3x3 convolution: the L2 block holds one
        // `weight_oc_stride/kernel`-byte row per kernel position and the
        // row's byte `c` is the weight for channel `c`. The per-channel
        // zero points come from the DM_LOAD_W bias block.
        let (weights, zero_points) = if cfg.mode == 0 {
            let row_bytes = if kernel != 0 && cfg.weight_oc_stride != 0 {
                (cfg.weight_oc_stride / kernel) as usize
            } else {
                32
            };
            let weights = self
                .l2_read(cfg.weights_addr, kernel as usize * row_bytes)?
                .to_vec();
            let zero_points = self.l2_read(cfg.bias_addr, c as usize)?.to_vec();
            (weights, zero_points)
        } else {
            (Vec::new(), Vec::new())
        };
        let (store_c, store_row) = if cfg.store_c_stride != 0 {
            (cfg.store_c_stride, cfg.store_row_stride)
        } else {
            (h_out * w_out, w_out)
        };
        let store_len = ((c - 1) * store_c + (h_out - 1) * store_row + w_out) as usize;
        let out_element = match act0_out {
            PdpOut::U8 => 1,
            _ => 2,
        };
        // Only the strided window is written; the remaining L2 bytes stay.
        let mut out = self
            .l2_read(cfg.store_addr, store_len * out_element)?
            .to_vec();
        for oc in 0..c {
            let block = self.l2_read(cfg.params_addr.wrapping_add(oc * 14), 14)?;
            let mut params = [0f32; 7];
            for (k, slot) in params.iter_mut().enumerate() {
                *slot = f16_to_f32(u16::from_le_bytes([block[k * 2], block[k * 2 + 1]]));
            }
            let weight_zp = i64::from(zero_points.get(oc as usize).copied().unwrap_or(0));
            let plane = (oc * h_in * w_in) as usize;
            for oh in 0..h_out {
                for ow in 0..w_out {
                    let mut value = 0i64;
                    for kh in 0..cfg.kernel_h {
                        let ih = (oh * cfg.stride_h + kh) as i32 - pad_top as i32;
                        if ih < 0 || ih >= h_in as i32 {
                            continue;
                        }
                        for kw in 0..cfg.kernel_w {
                            let iw = (ow * cfg.stride_w + kw) as i32 - pad_left as i32;
                            if iw < 0 || iw >= w_in as i32 {
                                continue;
                            }
                            let at = plane + (ih as u32 * w_in + iw as u32) as usize;
                            let raw = self.psum[at];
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
                                let pos = (kh * cfg.kernel_w + kw) as usize;
                                let row_bytes = if kernel != 0 && cfg.weight_oc_stride != 0 {
                                    (cfg.weight_oc_stride / kernel) as usize
                                } else {
                                    32
                                };
                                let byte = weights
                                    .get(pos * row_bytes + oc as usize)
                                    .copied()
                                    .unwrap_or(0);
                                value += act * (i64::from(byte) - weight_zp);
                            }
                        }
                    }
                    let bits = act0_quantize(value, cfg.shift, &params);
                    let index = (oc * store_c + oh * store_row + ow) as usize;
                    match act0_out {
                        PdpOut::U8 => {
                            out[index] = f16_to_f32(bits).round_ties_even().clamp(0.0, 255.0) as u8;
                        }
                        PdpOut::F16 => {
                            out[index * 2..index * 2 + 2].copy_from_slice(&bits.to_le_bytes());
                        }
                        PdpOut::I16 => {
                            let quantized =
                                f16_to_f32(bits).round_ties_even().clamp(-32767.0, 32767.0) as i16;
                            out[index * 2..index * 2 + 2].copy_from_slice(&quantized.to_le_bytes());
                        }
                    }
                }
            }
        }
        self.l2_write(cfg.store_addr, &out)
    }
}
