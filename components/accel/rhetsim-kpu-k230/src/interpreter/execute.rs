//! Instruction dispatch and execution for the KPU interpreter.

use super::*;
use rhetsim_kpu_k230_model_api::isa::Decoded;

impl<'a> Interpreter<'a> {
    /// Field value by name; 0 when the instruction has no such field, so
    /// callers can extract fields shared by several formats without
    /// branching.
    fn value(&self, insn: &Decoded, name: &str) -> u32 {
        insn.value(name).unwrap_or(0)
    }

    /// Execute one decoded instruction. Returns a stop reason when the
    /// instruction ends the program, otherwise advances `pc`.
    pub(super) fn execute(
        &mut self,
        insn: &Decoded,
        used: usize,
        steps: u64,
    ) -> Result<Option<Stop>, Fault> {
        let pc = self.pc;
        let next = pc.wrapping_add(used as u32);
        let rd = self.value(insn, "rd") as usize;
        let rs = self.value(insn, "rs") as usize;
        let rs1 = self.value(insn, "rs1") as usize;
        let rs2 = self.value(insn, "rs2") as usize;
        let off12 = sign_extend(self.value(insn, "offset"), 12);
        let imm12 = sign_extend(self.value(insn, "imm"), 12);

        let mut pc_next = next;
        match insn.mnemonic() {
            "LUI" => self.set_gpr(rd, self.value(insn, "imm") << 12),
            "AUIPC" => self.set_gpr(rd, pc.wrapping_add(self.value(insn, "imm") << 12)),
            "ADDI" => self.set_gpr(rd, self.gpr(rs).wrapping_add(imm12)),
            "ADD" => self.set_gpr(rd, self.gpr(rs1).wrapping_add(self.gpr(rs2))),
            "SUB" => self.set_gpr(rd, self.gpr(rs1).wrapping_sub(self.gpr(rs2))),
            "MUL" => self.set_gpr(rd, self.gpr(rs1).wrapping_mul(self.gpr(rs2))),
            "DIV" => {
                let a = self.gpr(rs1) as i32;
                let b = self.gpr(rs2) as i32;
                if b == 0 {
                    return Err(Fault::DivideByZero {
                        pc,
                        mnemonic: "DIV",
                    });
                }
                self.set_gpr(rd, a.wrapping_div(b) as u32);
            }
            "DIVU" => {
                let a = self.gpr(rs1);
                let b = self.gpr(rs2);
                if b == 0 {
                    return Err(Fault::DivideByZero {
                        pc,
                        mnemonic: "DIVU",
                    });
                }
                self.set_gpr(rd, a / b);
            }
            "REM" => {
                let a = self.gpr(rs1) as i32;
                let b = self.gpr(rs2) as i32;
                if b == 0 {
                    return Err(Fault::DivideByZero {
                        pc,
                        mnemonic: "REM",
                    });
                }
                self.set_gpr(rd, a.wrapping_rem(b) as u32);
            }
            "REMU" => {
                let a = self.gpr(rs1);
                let b = self.gpr(rs2);
                if b == 0 {
                    return Err(Fault::DivideByZero {
                        pc,
                        mnemonic: "REMU",
                    });
                }
                self.set_gpr(rd, a % b);
            }
            // Scalar loads and stores address the KPU's internal banked
            // memory (the vendor C-model resolves them through the 16-bank
            // table, not through DDR). Runtime tensor address tables live in
            // bank 0.
            "LB" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                let value = self.l2_read(addr, 1)?[0] as i8 as i32 as u32;
                self.set_gpr(rd, value);
            }
            "LBU" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                self.set_gpr(rd, u32::from(self.l2_read(addr, 1)?[0]));
            }
            "LH" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                let bytes = self.l2_read(addr, 2)?;
                let value = i16::from_le_bytes([bytes[0], bytes[1]]) as i32 as u32;
                self.set_gpr(rd, value);
            }
            "LHU" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                let bytes = self.l2_read(addr, 2)?;
                self.set_gpr(rd, u32::from(u16::from_le_bytes([bytes[0], bytes[1]])));
            }
            "LW" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                let bytes = self.l2_read(addr, 4)?;
                self.set_gpr(
                    rd,
                    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                );
            }
            "SB" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                let value = (self.gpr(rd) & 0xff) as u8;
                self.l2_write(addr, &[value])?;
            }
            "SH" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                let value = (self.gpr(rd) & 0xffff) as u16;
                self.l2_write(addr, &value.to_le_bytes())?;
            }
            "SW" => {
                let addr = self.gpr(rs).wrapping_add(off12);
                self.l2_write(addr, &self.gpr(rd).to_le_bytes())?;
            }
            "BEQ" => {
                if self.gpr(rs1) == self.gpr(rs2) {
                    pc_next = pc.wrapping_add(off12);
                }
            }
            "BNE" => {
                if self.gpr(rs1) != self.gpr(rs2) {
                    pc_next = pc.wrapping_add(off12);
                }
            }
            "BLT" => {
                if (self.gpr(rs1) as i32) < (self.gpr(rs2) as i32) {
                    pc_next = pc.wrapping_add(off12);
                }
            }
            "BLTU" => {
                if self.gpr(rs1) < self.gpr(rs2) {
                    pc_next = pc.wrapping_add(off12);
                }
            }
            "BGE" => {
                if (self.gpr(rs1) as i32) >= (self.gpr(rs2) as i32) {
                    pc_next = pc.wrapping_add(off12);
                }
            }
            "BGEU" => {
                if self.gpr(rs1) >= self.gpr(rs2) {
                    pc_next = pc.wrapping_add(off12);
                }
            }
            "JAL" => {
                let target = pc.wrapping_add(sign_extend(self.value(insn, "offset"), 20));
                self.set_gpr(rd, next);
                pc_next = target;
            }
            "JALR" => {
                let target = self.gpr(rs).wrapping_add(off12);
                self.set_gpr(rd, next);
                pc_next = target;
            }
            "END" => return Ok(Some(Stop::End { pc, steps })),
            "INTR" => {
                let num = self.gpr(rs);
                return Ok(Some(Stop::Interrupt { pc, num, steps }));
            }
            "FENCE" | "FENCE_I" => {}
            "CCR_DECL" => self.ccr_count = self.gpr(self.value(insn, "rnum") as usize),
            "CCR_SET" => {
                let ccr = self.value(insn, "ccr") as usize;
                let value = self.value(insn, "value");
                if let Some(slot) = self.ccr.get_mut(ccr) {
                    *slot = value;
                }
            }
            "CCR_CLR" => {
                let ccr = self.value(insn, "ccr") as usize;
                if let Some(slot) = self.ccr.get_mut(ccr) {
                    *slot = slot.saturating_sub(1);
                }
            }
            "SS_PACK_SHAPE" => {
                let rss = self.value(insn, "rss") as usize;
                let packed = (u64::from(self.gpr(self.value(insn, "rn") as usize)) << 48)
                    | (u64::from(self.gpr(self.value(insn, "rc") as usize)) << 32)
                    | (u64::from(self.gpr(self.value(insn, "rh") as usize)) << 16)
                    | u64::from(self.gpr(self.value(insn, "rw") as usize));
                if let Some(slot) = self.shape.get_mut(rss) {
                    *slot = packed;
                }
            }
            "SS_PACK_STRIDE" => {
                // The C-model packs strides as (n << 32) | (c << 16) | h,
                // unlike the (n, c, h, w) shape packing.
                let rss = self.value(insn, "rss") as usize;
                let packed = (u64::from(self.gpr(self.value(insn, "rn") as usize)) << 32)
                    | (u64::from(self.gpr(self.value(insn, "rc") as usize)) << 16)
                    | u64::from(self.gpr(self.value(insn, "rh") as usize));
                if let Some(slot) = self.shape.get_mut(rss) {
                    *slot = packed;
                }
            }
            "MMU_CONF" => {
                let mmu_id = self.value(insn, "mmu_id") as usize;
                let item = MmuItem {
                    start: self.gpr(self.value(insn, "rstart") as usize),
                    depth: self.gpr(self.value(insn, "rdepth") as usize),
                };
                if let Some(slot) = self.mmu.get_mut(mmu_id) {
                    *slot = item;
                }
            }
            "MMU_SETID" => {
                let mmu_id = self.value(insn, "mmu_id") as usize;
                let bank = (mmu_id as u32 & 0xf) << 28;
                self.set_gpr(rd, bank | (self.gpr(rd) & 0x0fff_ffff));
            }
            "L2_LOAD_CONF" | "L2_STORE_CONF" => {
                let stride_d = strides(self.shape(self.value(insn, "rstride_d") as usize));
                let stride_s = strides(self.shape(self.value(insn, "rstride_s") as usize));
                let conf = L2Config {
                    stride_d,
                    stride_s,
                    l2_datatype: self.value(insn, "l2_datatype") as u8,
                    ddr_datatype: self.value(insn, "ddr_datatype") as u8,
                };
                if insn.mnemonic() == "L2_LOAD_CONF" {
                    self.l2_load_conf = conf;
                } else {
                    self.l2_store_conf = conf;
                }
            }
            "L2_LOAD_W_CONF" => {
                self.l2_load_w_conf = L2LoadWConfig {
                    len_compressed: self.gpr(self.value(insn, "rlen_compressed") as usize),
                    len_decompressed: self.gpr(self.value(insn, "rlen_decompressed") as usize),
                    l2_datatype: self.value(insn, "l2_datatype") as u8,
                    ddr_datatype: self.value(insn, "ddr_datatype") as u8,
                    enable_decompress: self.value(insn, "enable_decompress") != 0,
                };
            }
            "L2_LOAD" => {
                let l2_addr = self.gpr(self.value(insn, "raddr_d") as usize);
                let ddr_addr = self.gpr(self.value(insn, "raddr_s") as usize);
                let shape = unpack_shape(self.shape(self.value(insn, "rshape") as usize));
                let conf = self.l2_load_conf;
                self.l2_transfer(l2_addr, ddr_addr, shape, conf, true)?;
            }
            "L2_STORE" => {
                let ddr_addr = self.gpr(self.value(insn, "raddr_d") as usize);
                let l2_addr = self.gpr(self.value(insn, "raddr_s") as usize);
                let shape = unpack_shape(self.shape(self.value(insn, "rshape") as usize));
                let conf = self.l2_store_conf;
                self.l2_transfer(l2_addr, ddr_addr, shape, conf, false)?;
            }
            "L2_LOAD_W" => {
                let l2_addr = self.gpr(self.value(insn, "raddr_d") as usize);
                let ddr_addr = self.gpr(self.value(insn, "raddr_s") as usize);
                let valid_c_num = self.gpr(self.value(insn, "rvalid_c_num") as usize);
                let group = valid_c_num
                    .checked_add(1)
                    .ok_or_else(|| dimension_fault(self.pc, "L2_LOAD_W"))?;
                self.conv.weight_group = group;
                if let Some(slot) = self
                    .weight_rows
                    .iter_mut()
                    .find(|(addr, _)| *addr == l2_addr)
                {
                    slot.1 = group;
                } else {
                    self.weight_rows.push((l2_addr, group));
                }
                let cfg = self.l2_load_w_conf;
                self.l2_load_weights(l2_addr, ddr_addr, valid_c_num, cfg)?;
            }
            "MFU_ACT1_CONF_STRIDE" => {}
            "MFU_ACT1_CONF_SRC1" => {
                if self.value(insn, "sid") == 0 {
                    self.mfu_act1.right_repeats =
                        self.gpr(self.value(insn, "rright_repeats") as usize).max(1);
                    self.mfu_act1.slice_repeats =
                        self.gpr(self.value(insn, "rslice_repeats") as usize).max(1);
                }
            }
            "MFU_ACT1_CONF_SRC2" => {
                if self.value(insn, "sid") == 0 {
                    self.mfu_act1.src_shape = self.shape(self.value(insn, "rshape") as usize);
                }
            }
            "MFU_ACT1_CONF_DEST" => {
                self.mfu_act1.dest_len = self.gpr(self.value(insn, "rlen") as usize);
                self.mfu_act1.dest_shape = self.shape(self.value(insn, "rshape") as usize);
            }
            "MFU_ACT1_CONF_DEQ" => {
                let sid = self.value(insn, "sid") as usize;
                let quant_type = self.value(insn, "quant_type") as u8;
                let scale = self.gpr(self.value(insn, "rscale") as usize) as u16;
                let bias = self.gpr(self.value(insn, "rbias") as usize) as u16;
                let shift = self.value(insn, "rshift_bits") as u8;
                if let Some(slot) = self.mfu_act1.deq_type.get_mut(sid) {
                    *slot = quant_type;
                }
                if let Some(slot) = self.mfu_act1.deq_scale.get_mut(sid) {
                    *slot = scale;
                }
                if let Some(slot) = self.mfu_act1.deq_bias.get_mut(sid) {
                    *slot = bias;
                }
                if let Some(slot) = self.mfu_act1.deq_shift.get_mut(sid) {
                    *slot = shift;
                }
            }
            "MFU_ACT1_CONF_QUANT" => {
                self.mfu_act1.quant_type = self.value(insn, "quant_type") as u8;
                self.mfu_act1.quant_shift = self.value(insn, "rshift_bits") as u8;
            }
            "MFU_ACT1_CONF" => {
                self.mfu_act1.funct4 = self.value(insn, "funct4") as u8;
                self.mfu_act1.is_by_channel = self.value(insn, "is_by_channel") != 0;
                self.mfu_act1.is_16_segments = self.value(insn, "is_16_segments") != 0;
            }
            "MFU_ACT1_COMPUTE" => {
                let dst = self.gpr(self.value(insn, "raddr_d1") as usize);
                let src = self.gpr(self.value(insn, "raddr_s1") as usize);
                let arg = self.gpr(self.value(insn, "raddr_arg") as usize);
                let src2 = self.gpr(self.value(insn, "raddr_s2") as usize);
                let cfg = self.mfu_act1;
                self.mfu_act1_compute(dst, src, src2, arg, cfg)?;
            }
            "DM_LOAD_L1_CONF" => {
                self.conv.if_datatype = self.value(insn, "datatype") as u8;
                let stride = strides(self.shape(self.value(insn, "rstride_s") as usize));
                self.conv.if_c_stride = stride.c.saturating_mul(stride.h);
                self.conv.if_row_stride = stride.h;
            }
            "DM_LOAD_L1" => {
                self.conv.if_addr = self.gpr(self.value(insn, "raddr_s") as usize);
                self.conv.if_shape = self.shape(self.value(insn, "rshape") as usize);
            }
            "DM_LOAD_W_CONF" => {
                self.conv.kernel_h = self.value(insn, "kernel_h");
                self.conv.kernel_w = self.value(insn, "kernel_w");
                let oc_stride = self.gpr(self.value(insn, "rstride_oc") as usize);
                self.conv.weight_oc_stride = oc_stride;
                self.pdp.weight_oc_stride = oc_stride;
            }
            "DM_LOAD_W_CONF2" => {
                self.conv.weight_groups = self.gpr(self.value(insn, "rgroups") as usize);
                self.conv.oc_per_group = self.gpr(self.value(insn, "rgoc") as usize);
                self.conv.out_channels = self
                    .conv
                    .weight_groups
                    .saturating_mul(self.conv.oc_per_group);
            }
            "PU_W_CONF" => {
                self.conv.kernel_h = self.value(insn, "kernel_h");
                self.conv.kernel_w = self.value(insn, "kernel_w");
            }
            "DM_LOAD_W_CONF_DEQ" => {}
            "DM_LOAD_W" => {
                let weights_addr = self.gpr(self.value(insn, "raddr_s") as usize);
                let bias_addr = self.gpr(self.value(insn, "raddr_bw") as usize);
                // `dest_type != 0` feeds the PDP0 unit, 0 feeds the conv unit.
                if self.value(insn, "dest_type") != 0 {
                    self.pdp.weights_addr = weights_addr;
                    self.pdp.bias_addr = bias_addr;
                } else {
                    self.conv.weights_addr = weights_addr;
                    self.conv.bias_addr = bias_addr;
                    // The weight block's row length comes from the L2_LOAD_W
                    // that filled this exact address, not the latest one.
                    if let Some((_, rows)) = self
                        .weight_rows
                        .iter()
                        .rev()
                        .find(|(addr, _)| *addr == self.conv.weights_addr)
                    {
                        self.conv.weight_group = *rows;
                    }
                }
            }
            "DM_LOAD_ACT0" => {
                let channel = self.value(insn, "dest_channel");
                let addr = self.gpr(self.value(insn, "raddr_s") as usize);
                if channel == 0 {
                    self.conv.act0_addr = addr;
                } else {
                    self.pdp.params_addr = addr;
                }
            }
            "DM_STORE_OF_CONF" => {
                self.conv.pending_store_datatype = self.value(insn, "datatype");
                let stride = strides(self.shape(self.value(insn, "rstride_d") as usize));
                self.conv.pending_store_c_stride = stride.c.saturating_mul(stride.h);
                self.conv.pending_store_row_stride = stride.h;
            }
            "DM_STORE_OF" => {
                let channel = self.value(insn, "src_channel");
                let addr = self.gpr(self.value(insn, "raddr_d") as usize);
                let datatype = self.conv.pending_store_datatype;
                if channel == 0 {
                    self.conv.store_addr = addr;
                    self.conv.store_datatype = datatype;
                    self.conv.store_c_stride = self.conv.pending_store_c_stride;
                    self.conv.store_row_stride = self.conv.pending_store_row_stride;
                } else {
                    self.pdp.store_addr = addr;
                    self.pdp.store_datatype = datatype;
                    self.pdp.store_c_stride = self.conv.pending_store_c_stride;
                    self.pdp.store_row_stride = self.conv.pending_store_row_stride;
                }
            }
            "ACT0_SRC1_CONF" => {
                let channel = self.value(insn, "channel");
                let shift = self.value(insn, "rshift_bits");
                if channel == 0 {
                    self.conv.act0_shift = shift;
                } else {
                    self.pdp.shift = shift;
                }
            }
            "ACT0_COMPUTE" => {
                let channel = self.value(insn, "channel");
                let datatype = self.value(insn, "dest_datatype");
                let target = self.value(insn, "target");
                if channel == 0 {
                    self.conv.act0_datatype = datatype;
                    self.conv.act0_target = target;
                } else {
                    self.pdp.act0_datatype = datatype;
                }
            }
            "PU_FETCHIF_CONF1" => {
                self.conv.stride_w = self.value(insn, "stride_w");
                self.conv.stride_h = self.value(insn, "stride_h");
            }
            "PU_FETCHIF_CONF2" => {}
            "PU_FETCHIF_CONF_DEQ" => {
                self.conv.if_quant = self.value(insn, "quant_type") as u8;
                self.conv.if_zero_point = self.gpr(self.value(insn, "rbx") as usize);
            }
            "PU_FETCHIF_CONF3" => {
                let padded = unpack_shape(self.shape(self.value(insn, "rshape") as usize));
                self.conv.padded_h = padded.h;
                self.conv.padded_w = padded.w;
                self.conv.if_offset = self.gpr(self.value(insn, "raddr_s") as usize);
            }
            "PU_FETCHIF_CONF4" => {
                let sspad = unpack_shape(self.shape(self.value(insn, "sspad") as usize));
                self.conv.pad_top = sspad.n;
                self.conv.pad_bottom = sspad.c;
                self.conv.pad_left = sspad.h;
                self.conv.pad_right = sspad.w;
            }
            "PU_OF_CONF1" => {
                self.conv.out_channels = self.gpr(self.value(insn, "rgoc") as usize);
            }
            "PU_OF_CONF2" => {
                self.conv.out_shape = self.shape(self.value(insn, "rshape_d") as usize);
            }
            "PU_COMPUTE_CONF" => {
                self.conv.load_psum = self.value(insn, "load_psum") != 0;
                self.conv.clr_psum = self.value(insn, "clr_psum") != 0;
                self.conv.dest_target = self.value(insn, "dest_target");
                self.conv.mode = self.value(insn, "mode");
            }
            "PU_COMPUTE" => {
                let cfg = self.conv;
                let of_shift_mode = self.value(insn, "of_shift_mode");
                self.conv_compute(cfg, of_shift_mode)?;
            }
            "PU_PDP0_W_CONF" => {
                self.pdp.kernel_h = self.value(insn, "kernel_h");
                self.pdp.kernel_w = self.value(insn, "kernel_w");
            }
            "PU_PDP0_MODE_CONF" => {
                self.pdp.mode = self.value(insn, "mode");
            }
            "PU_PDP0_FETCHIF_CONF1" => {
                self.pdp.stride_w = self.value(insn, "stride_w");
                self.pdp.stride_h = self.value(insn, "stride_h");
            }
            "PU_PDP0_FETCHIF_CONF2" => {}
            "PU_PDP0_FETCHIF_CONF3" => {
                self.pdp.in_shape = self.shape(self.value(insn, "rshape") as usize);
            }
            "PU_PDP0_FETCHIF_CONF4" => {
                let sspad = unpack_shape(self.shape(self.value(insn, "sspad") as usize));
                self.pdp.pad_top = sspad.n;
                self.pdp.pad_bottom = sspad.c;
                self.pdp.pad_left = sspad.h;
                self.pdp.pad_right = sspad.w;
            }
            "PU_PDP0_CONF_DEQ" => {
                self.pdp.if_quant = self.value(insn, "quant_type") as u8;
                self.pdp.if_zero_point = self.gpr(self.value(insn, "rbx") as usize);
            }
            "PU_PDP0_OF_CONF" => {
                self.pdp.out_shape = self.shape(self.value(insn, "rshape_d") as usize);
            }
            "PU_PDP0_COMPUTE" => {
                let cfg = self.pdp;
                self.pdp_compute(cfg)?;
            }
            "EXTRW"
            | "EXTRAW"
            | "DM_CONF_BROADCAST"
            | "PU_FORWARD_PSUM"
            | "MFU_PDP1_CONF1"
            | "MFU_PDP1_CONF2"
            | "MFU_PDP1_CONF3"
            | "MFU_PDP1_CONF4"
            | "MFU_PDP1_CONF_DEQ"
            | "MFU_PDP1_CONF_QUANT"
            | "MFU_TRANSPOSE_CONF"
            | "MFU_MEMCPY"
            | "MFU_MEMSET"
            | "MFU_TRANSPOSE"
            | "MFU_PDP1_COMPUTE"
            | "AI2D_COMPUTE" => {
                return Err(Fault::Unsupported {
                    pc,
                    mnemonic: insn.mnemonic(),
                });
            }
            other => {
                return Err(Fault::Unsupported {
                    pc,
                    mnemonic: other,
                });
            }
        }
        self.pc = pc_next;
        Ok(None)
    }
}

/// Sign-extend the low `bits` of `value`.
fn sign_extend(value: u32, bits: u32) -> u32 {
    let shift = 32 - bits;
    (((value << shift) as i32) >> shift) as u32
}
