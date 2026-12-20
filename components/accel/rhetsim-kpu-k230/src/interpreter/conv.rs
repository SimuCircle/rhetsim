//! PU convolution compute for the KPU interpreter.

use super::numeric::act0_quantize;
use super::*;

impl<'a> Interpreter<'a> {
    /// Execute the deferred conv pipeline: 3x3/1x1 quantized convolution from
    /// the L2 input buffer, per-output-channel zero points and fp16 scales,
    /// followed by the ACT0 fixed-point requantization and the DM store.
    pub fn conv_compute(&mut self, cfg: ConvState, of_shift_mode: u32) -> Result<(), Fault> {
        if cfg.mode != 0 {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_COMPUTE[mode]",
            });
        }
        if cfg.dest_target > 1 {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_COMPUTE[target]",
            });
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Act0Out {
            U8,
            F16,
            I16,
        }
        let to_psum = cfg.dest_target == 0 || cfg.act0_target == 0;
        let act0_out = if cfg.dest_target == 0 {
            Act0Out::U8
        } else {
            match cfg.act0_datatype {
                0 => Act0Out::U8,
                2 => Act0Out::F16,
                3 => Act0Out::I16,
                _ => {
                    return Err(Fault::Unsupported {
                        pc: self.pc,
                        mnemonic: "PU_COMPUTE[datatype]",
                    })
                }
            }
        };
        let input = unpack_shape(cfg.if_shape);
        let output = unpack_shape(cfg.out_shape);
        let c_in = input.c;
        let h_in = input.h;
        let w_in = input.w;
        let c_out = if output.c != 0 {
            output.c
        } else {
            cfg.out_channels
        };
        let h_out = output.h;
        let w_out = output.w;
        if c_in == 0 || h_in == 0 || w_in == 0 || c_out == 0 || h_out == 0 || w_out == 0 {
            return Ok(());
        }
        // Grouped convolution: `weight_group` is the number of input
        // channels per group, `weight_groups` the number of groups and
        // `oc_per_group` how many output channels share a group.
        let group_size = cfg.weight_group.max(1);
        let groups = cfg.weight_groups.max(1);
        let oc_per_group = cfg.oc_per_group.max(1);
        if groups.saturating_mul(group_size) != c_in {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_COMPUTE[group]",
            });
        }
        // `sspad` carries the per-side padding as (top, bottom, left,
        // right); the fetch shape includes it.  The window starts at
        // `oh*stride - top` / `ow*stride - left`; the bottom/right padding
        // falls out of the bounds check.
        let (pad_top, pad_left) = (cfg.pad_top, cfg.pad_left);
        let kernel = cfg.kernel_h * cfg.kernel_w;
        // Source strides are in elements; fall back to NCHW when the
        // DM_LOAD_L1 stride was not captured.
        let element = if cfg.if_datatype == 2 { 2usize } else { 1 };
        let (if_c_stride, if_row_stride) = if cfg.if_c_stride != 0 {
            (cfg.if_c_stride, cfg.if_row_stride)
        } else {
            (h_in * w_in, w_in)
        };
        let input_len =
            ((c_in - 1) * if_c_stride + (h_in - 1) * if_row_stride + w_in) as usize * element;
        // The DM store keeps a padded plane when its stride is larger than
        // the tight h_out*w_out layout.
        let (store_c_stride, store_row_stride) = if cfg.store_c_stride != 0 {
            (cfg.store_c_stride, cfg.store_row_stride)
        } else {
            (h_out * w_out, w_out)
        };
        let store_len =
            ((c_out - 1) * store_c_stride + (h_out - 1) * store_row_stride + w_out) as usize;
        let len = (c_out * h_out * w_out) as usize;
        let mut psum_out = vec![0i32; len];
        let out_element = if to_psum || act0_out == Act0Out::U8 {
            1
        } else {
            2
        };
        // `DM_STORE_OF` only writes the strided h_out*w_out window of each
        // channel plane; the gaps keep whatever the L2 already held (the
        // vendor C-model does not zero them).
        let mut out = if to_psum {
            Vec::new()
        } else {
            self.l2_read(cfg.store_addr, store_len * out_element)?
                .to_vec()
        };
        let zero_points = self.l2_read(cfg.bias_addr, c_out as usize)?.to_vec();
        let act0_params = if cfg.dest_target == 1 {
            self.l2_read(cfg.act0_addr, (c_out * 14) as usize)?.to_vec()
        } else {
            Vec::new()
        };
        // Weight layout in L2: one row per (output channel, kernel
        // position) holding the group's input channels; the row width comes
        // from DM_LOAD_W_CONF.rstride_oc and is 24 bytes for the official
        // model's 3x3 convolutions.
        let weight_row = if kernel != 0 && cfg.weight_oc_stride != 0 {
            (cfg.weight_oc_stride / kernel) as usize
        } else {
            24
        };
        let weights = self
            .l2_read(cfg.weights_addr, (c_out * kernel) as usize * weight_row)?
            .to_vec();
        let plane = self.l2_read(cfg.if_addr, input_len)?.to_vec();
        if cfg.clr_psum {
            self.psum.clear();
        }
        for oc in 0..c_out {
            let zero_point = i64::from(zero_points[oc as usize]);
            let mut block = [0f32; 7];
            if cfg.dest_target == 1 {
                for (k, slot) in block.iter_mut().enumerate() {
                    let at = (oc * 14 + k as u32 * 2) as usize;
                    *slot = f16_to_f32(u16::from_le_bytes([act0_params[at], act0_params[at + 1]]));
                }
            }
            let group_index = (oc / oc_per_group).min(groups - 1);
            let ic_base = group_index * group_size;
            for oh in 0..h_out {
                for ow in 0..w_out {
                    let mut total = 0i64;
                    // The C-model accumulates one partial sum per kernel row
                    // and applies the output shift to each row separately.
                    for kh in 0..cfg.kernel_h {
                        let mut row = 0i64;
                        for kw in 0..cfg.kernel_w {
                            let ih = oh * cfg.stride_h + kh;
                            let iw = ow * cfg.stride_w + kw;
                            if ih < pad_top
                                || ih >= h_in + pad_top
                                || iw < pad_left
                                || iw >= w_in + pad_left
                            {
                                continue;
                            }
                            let ih = ih - pad_top;
                            let iw = iw - pad_left;
                            let g = oc * kernel + kh * cfg.kernel_w + kw;
                            for v30 in 0..group_size {
                                let ic = ic_base + v30;
                                if ic >= c_in {
                                    continue;
                                }
                                let weight =
                                    i64::from(weights[(g as usize) * weight_row + v30 as usize])
                                        - zero_point;
                                let index_in = ic * if_c_stride + ih * if_row_stride + iw;
                                let byte = if cfg.if_datatype == 2 {
                                    // i16 input split into low/high byte planes;
                                    // the fetch selects the plane by RADDR_S.
                                    let at = index_in as usize * 2;
                                    let value = u16::from_le_bytes([plane[at], plane[at + 1]]);
                                    if cfg.if_offset != 0 {
                                        (value >> 8) as u8
                                    } else {
                                        value as u8
                                    }
                                } else {
                                    plane[index_in as usize]
                                };
                                // The unsigned fetch subtracts the DEQ zero
                                // point; the signed fetch uses the byte as is.
                                let act = if cfg.if_quant == 2 {
                                    i64::from(byte as i8)
                                } else {
                                    i64::from(byte) - i64::from(cfg.if_zero_point & 0xff)
                                };
                                row += act * weight;
                            }
                        }
                        total += match of_shift_mode {
                            1 => row << 4,
                            2 => row >> 4,
                            _ => row,
                        };
                    }
                    let index = (oc * h_out * w_out + oh * w_out + ow) as usize;
                    let store_index = (oc * store_c_stride + oh * store_row_stride + ow) as usize;
                    let mut value = total;
                    if cfg.load_psum {
                        value += i64::from(self.psum.get(index).copied().unwrap_or(0));
                    }
                    let value = value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                    psum_out[index] = value;
                    if cfg.dest_target == 0 {
                        continue;
                    }
                    let bits = act0_quantize(i64::from(value), cfg.act0_shift, &block);
                    if cfg.act0_target == 0 {
                        psum_out[index] =
                            i32::from(f16_to_f32(bits).round_ties_even().clamp(0.0, 255.0) as u8);
                        continue;
                    }
                    match act0_out {
                        Act0Out::U8 => {
                            out[store_index] =
                                f16_to_f32(bits).round_ties_even().clamp(0.0, 255.0) as u8;
                        }
                        Act0Out::F16 => {
                            out[store_index * 2..store_index * 2 + 2]
                                .copy_from_slice(&bits.to_le_bytes());
                        }
                        Act0Out::I16 => {
                            // The tensor store rounds to nearest even and
                            // saturates to [-32767, 32767].
                            let quantized =
                                f16_to_f32(bits).round_ties_even().clamp(-32767.0, 32767.0) as i16;
                            out[store_index * 2..store_index * 2 + 2]
                                .copy_from_slice(&quantized.to_le_bytes());
                        }
                    }
                }
            }
        }
        // The psum buffer is updated when the PU targets it directly, when
        // ACT0 writes its quantized result there, and when a second pass
        // accumulates on top of the existing psum (load_psum).
        if to_psum || (cfg.dest_target == 1 && cfg.load_psum) {
            self.psum = psum_out;
            self.psum_shape = Shape {
                n: output.n.max(1),
                c: c_out,
                h: h_out,
                w: w_out,
            };
        }
        if to_psum {
            Ok(())
        } else {
            self.l2_write(cfg.store_addr, &out)
        }
    }
}
