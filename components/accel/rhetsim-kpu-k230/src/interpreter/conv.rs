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
        let pc = self.pc;
        let mnemonic = "PU_COMPUTE";
        let dim = || dimension_fault(pc, mnemonic);
        let to_usize = |value: u64| -> Result<usize, Fault> {
            usize::try_from(value).map_err(|_| dimension_fault(pc, mnemonic))
        };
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
        let c_in = u64::from(input.c);
        let h_in = u64::from(input.h);
        let w_in = u64::from(input.w);
        let c_out = if output.c != 0 {
            u64::from(output.c)
        } else {
            u64::from(cfg.out_channels)
        };
        let h_out = u64::from(output.h);
        let w_out = u64::from(output.w);
        if c_in == 0 || h_in == 0 || w_in == 0 || c_out == 0 || h_out == 0 || w_out == 0 {
            return Ok(());
        }
        if [c_in, h_in, w_in, c_out, h_out, w_out]
            .iter()
            .any(|value| *value > MAX_TENSOR_DIM)
            || u64::from(cfg.kernel_h) > MAX_TENSOR_DIM
            || u64::from(cfg.kernel_w) > MAX_TENSOR_DIM
        {
            return Err(dim());
        }
        // Grouped convolution: `weight_group` is the number of input
        // channels per group, `weight_groups` the number of groups and
        // `oc_per_group` how many output channels share a group.
        let group_size = u64::from(cfg.weight_group.max(1));
        let groups = u64::from(cfg.weight_groups.max(1));
        let oc_per_group = u64::from(cfg.oc_per_group.max(1));
        if groups.checked_mul(group_size).ok_or_else(dim)? != c_in {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "PU_COMPUTE[group]",
            });
        }
        // `sspad` carries the per-side padding as (top, bottom, left,
        // right); the fetch shape includes it.  The window starts at
        // `oh*stride - top` / `ow*stride - left`; the bottom/right padding
        // falls out of the bounds check.
        let (pad_top, pad_left) = (u64::from(cfg.pad_top), u64::from(cfg.pad_left));
        let kernel = u64::from(cfg.kernel_h)
            .checked_mul(u64::from(cfg.kernel_w))
            .ok_or_else(dim)?;
        // Source strides are in elements; fall back to NCHW when the
        // DM_LOAD_L1 stride was not captured.
        let element = if cfg.if_datatype == 2 { 2u64 } else { 1 };
        let (if_c_stride, if_row_stride) = if cfg.if_c_stride != 0 {
            (u64::from(cfg.if_c_stride), u64::from(cfg.if_row_stride))
        } else {
            (h_in.checked_mul(w_in).ok_or_else(dim)?, w_in)
        };
        let input_elements = c_in
            .checked_sub(1)
            .and_then(|value| value.checked_mul(if_c_stride))
            .and_then(|value| {
                h_in.checked_sub(1)
                    .and_then(|rows| rows.checked_mul(if_row_stride))
                    .and_then(|rows| value.checked_add(rows))
            })
            .and_then(|value| value.checked_add(w_in))
            .ok_or_else(dim)?;
        let input_len = input_elements.checked_mul(element).ok_or_else(dim)?;
        if input_len > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let input_len = to_usize(input_len)?;
        // The DM store keeps a padded plane when its stride is larger than
        // the tight h_out*w_out layout.
        let (store_c_stride, store_row_stride) = if cfg.store_c_stride != 0 {
            (
                u64::from(cfg.store_c_stride),
                u64::from(cfg.store_row_stride),
            )
        } else {
            (h_out.checked_mul(w_out).ok_or_else(dim)?, w_out)
        };
        let store_elements = c_out
            .checked_sub(1)
            .and_then(|value| value.checked_mul(store_c_stride))
            .and_then(|value| {
                h_out
                    .checked_sub(1)
                    .and_then(|rows| rows.checked_mul(store_row_stride))
                    .and_then(|rows| value.checked_add(rows))
            })
            .and_then(|value| value.checked_add(w_out))
            .ok_or_else(dim)?;
        let output_plane = h_out.checked_mul(w_out).ok_or_else(dim)?;
        let len = c_out.checked_mul(output_plane).ok_or_else(dim)?;
        let out_element = if to_psum || act0_out == Act0Out::U8 {
            1u64
        } else {
            2
        };
        let store_bytes = store_elements.checked_mul(out_element).ok_or_else(dim)?;
        let psum_bytes = len.checked_mul(4).ok_or_else(dim)?;
        if store_bytes > MAX_TENSOR_BYTES || psum_bytes > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let len_usize = to_usize(len)?;
        let c_out_usize = to_usize(c_out)?;
        // Upper bound on the convolution inner-loop iterations.
        let ops = len
            .checked_mul(kernel)
            .and_then(|value| value.checked_mul(group_size))
            .ok_or_else(dim)?;
        if ops > MAX_COMPUTE_OPS {
            return Err(dim());
        }
        let mut psum_out = Vec::new();
        psum_out.try_reserve_exact(len_usize).map_err(|_| dim())?;
        psum_out.resize(len_usize, 0i32);
        // `DM_STORE_OF` only writes the strided h_out*w_out window of each
        // channel plane; the gaps keep whatever the L2 already held (the
        // vendor C-model does not zero them).
        let mut out = if to_psum {
            Vec::new()
        } else {
            self.l2_read(cfg.store_addr, to_usize(store_bytes)?)?
                .to_vec()
        };
        let zero_points = self.l2_read(cfg.bias_addr, c_out_usize)?.to_vec();
        let act0_params = if cfg.dest_target == 1 {
            let params_len = c_out.checked_mul(14).ok_or_else(dim)?;
            let params_len = usize::try_from(params_len).map_err(|_| dim())?;
            self.l2_read(cfg.act0_addr, params_len)?.to_vec()
        } else {
            Vec::new()
        };
        // Weight layout in L2: one row per (output channel, kernel
        // position) holding the group's input channels; the row width comes
        // from DM_LOAD_W_CONF.rstride_oc and is 24 bytes for the official
        // model's 3x3 convolutions.
        let weight_row = if kernel != 0 && cfg.weight_oc_stride != 0 {
            u64::from(cfg.weight_oc_stride) / kernel
        } else {
            24
        };
        if weight_row < group_size || weight_row > MAX_TENSOR_DIM {
            return Err(dim());
        }
        let weights_len = c_out
            .checked_mul(kernel)
            .and_then(|value| value.checked_mul(weight_row))
            .ok_or_else(dim)?;
        if weights_len > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let weights_len = usize::try_from(weights_len).map_err(|_| dim())?;
        let weights = self.l2_read(cfg.weights_addr, weights_len)?.to_vec();
        let plane = self.l2_read(cfg.if_addr, input_len)?.to_vec();
        if cfg.clr_psum {
            self.psum.clear();
        }
        for oc in 0..c_out {
            let oc_index = to_usize(oc)?;
            let zero_point = i64::from(*zero_points.get(oc_index).ok_or_else(dim)?);
            let mut block = [0f32; 7];
            if cfg.dest_target == 1 {
                for (k, slot) in block.iter_mut().enumerate() {
                    let at = oc
                        .checked_mul(14)
                        .and_then(|base| {
                            u64::try_from(k)
                                .ok()
                                .and_then(|k| k.checked_mul(2))
                                .and_then(|offset| base.checked_add(offset))
                        })
                        .ok_or_else(dim)?;
                    let at = to_usize(at)?;
                    let Some(chunk) = act0_params.get(at..at + 2) else {
                        return Err(dim());
                    };
                    *slot = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
                }
            }
            let group_index = (oc / oc_per_group).min(groups.saturating_sub(1));
            let ic_base = group_index.checked_mul(group_size).ok_or_else(dim)?;
            for oh in 0..h_out {
                for ow in 0..w_out {
                    let mut total = 0i64;
                    // The C-model accumulates one partial sum per kernel row
                    // and applies the output shift to each row separately.
                    for kh in 0..u64::from(cfg.kernel_h) {
                        let mut row = 0i64;
                        for kw in 0..u64::from(cfg.kernel_w) {
                            let ih = oh
                                .checked_mul(u64::from(cfg.stride_h))
                                .and_then(|value| value.checked_add(kh))
                                .ok_or_else(dim)?;
                            let iw = ow
                                .checked_mul(u64::from(cfg.stride_w))
                                .and_then(|value| value.checked_add(kw))
                                .ok_or_else(dim)?;
                            let input_h = h_in.checked_add(pad_top).ok_or_else(dim)?;
                            let input_w = w_in.checked_add(pad_left).ok_or_else(dim)?;
                            if ih < pad_top || ih >= input_h || iw < pad_left || iw >= input_w {
                                continue;
                            }
                            let ih = ih - pad_top;
                            let iw = iw - pad_left;
                            let g = oc
                                .checked_mul(kernel)
                                .and_then(|value| {
                                    kh.checked_mul(u64::from(cfg.kernel_w))
                                        .and_then(|offset| value.checked_add(offset))
                                })
                                .and_then(|value| value.checked_add(kw))
                                .ok_or_else(dim)?;
                            for v30 in 0..group_size {
                                let ic = ic_base.checked_add(v30).ok_or_else(dim)?;
                                if ic >= c_in {
                                    continue;
                                }
                                let weight_index = g
                                    .checked_mul(weight_row)
                                    .and_then(|value| value.checked_add(v30))
                                    .and_then(|value| usize::try_from(value).ok())
                                    .ok_or_else(dim)?;
                                let weight_byte = *weights.get(weight_index).ok_or_else(dim)?;
                                let weight = i64::from(weight_byte) - zero_point;
                                let index_in = ic
                                    .checked_mul(if_c_stride)
                                    .and_then(|value| {
                                        ih.checked_mul(if_row_stride)
                                            .and_then(|offset| value.checked_add(offset))
                                    })
                                    .and_then(|value| value.checked_add(iw))
                                    .ok_or_else(dim)?;
                                let byte = if cfg.if_datatype == 2 {
                                    // i16 input split into low/high byte planes;
                                    // the fetch selects the plane by RADDR_S.
                                    let at = index_in.checked_mul(2).ok_or_else(dim)?;
                                    let at = to_usize(at)?;
                                    let Some(chunk) = plane.get(at..at + 2) else {
                                        return Err(dim());
                                    };
                                    let value = u16::from_le_bytes([chunk[0], chunk[1]]);
                                    if cfg.if_offset != 0 {
                                        (value >> 8) as u8
                                    } else {
                                        value as u8
                                    }
                                } else {
                                    let at = to_usize(index_in)?;
                                    *plane.get(at).ok_or_else(dim)?
                                };
                                // The unsigned fetch subtracts the DEQ zero
                                // point; the signed fetch uses the byte as is.
                                let act = if cfg.if_quant == 2 {
                                    i64::from(byte as i8)
                                } else {
                                    i64::from(byte) - i64::from(cfg.if_zero_point & 0xff)
                                };
                                row = row.saturating_add(act.saturating_mul(weight));
                            }
                        }
                        total = total.saturating_add(match of_shift_mode {
                            1 => row << 4,
                            2 => row >> 4,
                            _ => row,
                        });
                    }
                    let index = oc
                        .checked_mul(output_plane)
                        .and_then(|value| {
                            oh.checked_mul(w_out)
                                .and_then(|offset| value.checked_add(offset))
                        })
                        .and_then(|value| value.checked_add(ow))
                        .and_then(|value| usize::try_from(value).ok())
                        .ok_or_else(dim)?;
                    let store_index = oc
                        .checked_mul(store_c_stride)
                        .and_then(|value| {
                            oh.checked_mul(store_row_stride)
                                .and_then(|offset| value.checked_add(offset))
                        })
                        .and_then(|value| value.checked_add(ow))
                        .and_then(|value| usize::try_from(value).ok())
                        .ok_or_else(dim)?;
                    let mut value = total;
                    if cfg.load_psum {
                        value = value
                            .saturating_add(i64::from(self.psum.get(index).copied().unwrap_or(0)));
                    }
                    let value = value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                    *psum_out.get_mut(index).ok_or_else(dim)? = value;
                    if cfg.dest_target == 0 {
                        continue;
                    }
                    let bits = act0_quantize(i64::from(value), cfg.act0_shift, &block);
                    if cfg.act0_target == 0 {
                        *psum_out.get_mut(index).ok_or_else(dim)? =
                            i32::from(f16_to_f32(bits).round_ties_even().clamp(0.0, 255.0) as u8);
                        continue;
                    }
                    match act0_out {
                        Act0Out::U8 => {
                            let slot = out.get_mut(store_index).ok_or_else(dim)?;
                            *slot = f16_to_f32(bits).round_ties_even().clamp(0.0, 255.0) as u8;
                        }
                        Act0Out::F16 => {
                            let at = store_index.checked_mul(2).ok_or_else(dim)?;
                            let Some(chunk) = out.get_mut(at..at + 2) else {
                                return Err(dim());
                            };
                            chunk.copy_from_slice(&bits.to_le_bytes());
                        }
                        Act0Out::I16 => {
                            // The tensor store rounds to nearest even and
                            // saturates to [-32767, 32767].
                            let quantized =
                                f16_to_f32(bits).round_ties_even().clamp(-32767.0, 32767.0) as i16;
                            let at = store_index.checked_mul(2).ok_or_else(dim)?;
                            let Some(chunk) = out.get_mut(at..at + 2) else {
                                return Err(dim());
                            };
                            chunk.copy_from_slice(&quantized.to_le_bytes());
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
                c: c_out as u32,
                h: h_out as u32,
                w: w_out as u32,
            };
        }
        if to_psum {
            Ok(())
        } else {
            self.l2_write(cfg.store_addr, &out)
        }
    }
}
