//! Shared geometry/configuration state of the KPU (GNNE) model.

/// Dimension counts stored by `SS_PACK_STRIDE`.
///
/// The vendor C-model (`L2Load::Load` / `L2Store::Store`) multiplies the
/// three packed fields together to derive element strides: the low field is
/// the innermost row count, the middle the next count and the high field the
/// outermost count.  A contiguous NCHW copy therefore packs `(c, h, w)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Strides {
    pub n: u32,
    pub c: u32,
    pub h: u32,
}

impl Strides {
    /// Cumulative element strides `(batch, channel, row)` derived from the
    /// packed dimension counts.
    pub fn element_strides(&self) -> (u64, u64, u64) {
        let row = u64::from(self.h);
        let channel = u64::from(self.c) * row;
        let batch = u64::from(self.n) * channel;
        (batch, channel, row)
    }

    /// Checked cumulative strides for guest-controlled `SS_PACK_STRIDE`
    /// configurations.
    pub fn checked_element_strides(&self) -> Option<(u64, u64, u64)> {
        let row = u64::from(self.h);
        let channel = u64::from(self.c).checked_mul(row)?;
        let batch = u64::from(self.n).checked_mul(channel)?;
        Some((batch, channel, row))
    }
}

/// `L2_LOAD_CONF` / `L2_STORE_CONF` state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct L2Config {
    /// Destination strides (shape-register operands are element counts).
    pub stride_d: Strides,
    /// Source strides.
    pub stride_s: Strides,
    /// `L2_DATATYPE`: 0=i8, 1=fp16, 2=i16.
    pub l2_datatype: u8,
    /// `DDR_DATATYPE`: 0=i8, 1=fp16, 2=fp32, 3=i4, 4=i6, 5=i16.
    pub ddr_datatype: u8,
}

/// `L2_LOAD_W_CONF` state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct L2LoadWConfig {
    pub len_compressed: u32,
    pub len_decompressed: u32,
    pub l2_datatype: u8,
    pub ddr_datatype: u8,
    pub enable_decompress: bool,
}

/// PDP0 state (the post-conv pooling / depthwise stage).
#[derive(Debug, Clone, Copy, Default)]
pub struct PdpState {
    pub kernel_h: u32,
    pub kernel_w: u32,
    pub stride_w: u32,
    pub stride_h: u32,
    /// `PU_PDP0_FETCHIF_CONF4.sspad`: the packed shape fields carry
    /// (top, bottom, left, right) padding.
    pub pad_top: u32,
    pub pad_bottom: u32,
    pub pad_left: u32,
    pub pad_right: u32,
    /// `PU_PDP0_FETCHIF_CONF3.rshape`: fetch shape (input plus padding).
    pub in_shape: u64,
    pub out_shape: u64,
    /// `DM_LOAD_W.dest_type != 0` weight block and per-channel zero points.
    pub weights_addr: u32,
    pub bias_addr: u32,
    /// `DM_LOAD_W_CONF.rstride_oc`: weight bytes per output channel.
    pub weight_oc_stride: u32,
    /// `PU_PDP0_CONF_DEQ`: input fetch format and zero point.
    pub if_quant: u8,
    pub if_zero_point: u32,
    pub params_addr: u32,
    pub shift: u32,
    pub mode: u32,
    pub store_addr: u32,
    pub store_datatype: u32,
    pub store_c_stride: u32,
    pub store_row_stride: u32,
    pub act0_datatype: u32,
}

/// Deferred conv/PU pipeline state built by the DM/PU/ACT0 config
/// instructions and executed by `PU_COMPUTE`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConvState {
    pub if_addr: u32,
    pub if_shape: u64,
    /// `DM_LOAD_L1_CONF.datatype`: 0 = u8, 2 = i16 (split low/high planes).
    pub if_datatype: u8,
    /// `PU_FETCHIF_CONF3.raddr_s`: byte offset of the fetched plane inside a
    /// channel (0 = low byte plane, 0x200 = high byte plane for i16 input).
    pub if_offset: u32,
    /// `PU_FETCHIF_CONF_DEQ.quant_type`: 1 = unsigned bytes, 2 = signed bytes.
    pub if_quant: u8,
    /// `PU_FETCHIF_CONF_DEQ.rbx`: input zero point for the unsigned fetch.
    pub if_zero_point: u32,
    /// `DM_LOAD_L1_CONF.rstride_s`: source channel stride (in elements).
    pub if_c_stride: u32,
    /// `DM_LOAD_L1_CONF.rstride_s`: source row stride (in elements).
    pub if_row_stride: u32,
    pub weights_addr: u32,
    pub bias_addr: u32,
    pub kernel_h: u32,
    pub kernel_w: u32,
    pub stride_w: u32,
    pub stride_h: u32,
    pub pad_w: u32,
    pub pad_h: u32,
    /// `PU_FETCHIF_CONF4.sspad`: the packed shape fields carry
    /// (top, bottom, left, right) padding.
    pub pad_top: u32,
    pub pad_bottom: u32,
    pub pad_left: u32,
    pub pad_right: u32,
    pub out_channels: u32,
    pub out_shape: u64,
    pub padded_h: u32,
    pub padded_w: u32,
    pub act0_addr: u32,
    pub act0_shift: u32,
    pub act0_datatype: u32,
    pub act0_target: u32,
    pub store_addr: u32,
    pub store_datatype: u32,
    /// `DM_STORE_OF_CONF.rstride_d`: destination channel stride (elements).
    pub store_c_stride: u32,
    /// `DM_STORE_OF_CONF.rstride_d`: destination row stride (elements).
    pub store_row_stride: u32,
    pub pending_store_datatype: u32,
    pub pending_store_c_stride: u32,
    pub pending_store_row_stride: u32,
    pub dest_target: u32,
    pub load_psum: bool,
    pub clr_psum: bool,
    pub mode: u32,
    /// Input channels per weight group (`L2_LOAD_W.rvalid_c_num` + 1).
    pub weight_group: u32,
    /// `DM_LOAD_W_CONF.rstride_oc`: weight bytes per output channel.
    pub weight_oc_stride: u32,
    /// `DM_LOAD_W_CONF2.rgroups`: number of weight groups.
    pub weight_groups: u32,
    /// `DM_LOAD_W_CONF2.rgoc`: output channels per group.
    pub oc_per_group: u32,
}

/// `MFU_ACT1_*` configuration (only the linear-activation path is modeled).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MfuAct1Config {
    pub dest_len: u32,
    pub dest_shape: u64,
    /// `MFU_ACT1_CONF_SRC2(sid=0).rshape`: tensor fed to the unit.
    pub src_shape: u64,
    /// `MFU_ACT1_CONF_SRC1(sid=0)` replication factors: the source is
    /// expanded to the destination by repeating each row `slice_repeats`
    /// times and each element `right_repeats` times.
    pub right_repeats: u32,
    pub slice_repeats: u32,
    pub quant_type: u8,
    pub quant_shift: u8,
    pub deq_type: [u8; 2],
    /// Per-sid dequant scale/bias, resolved from the GPRs at config time and
    /// truncated to 16 bits (the C-model keeps them in short fields).
    pub deq_scale: [u16; 2],
    pub deq_bias: [u16; 2],
    pub deq_shift: [u8; 2],
    pub funct4: u8,
    pub is_by_channel: bool,
    pub is_16_segments: bool,
}
