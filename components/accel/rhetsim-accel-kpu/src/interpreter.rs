//! Functional interpreter core for the K230 KPU (GNNE) program.
//!
//! Semantics follow the vendor C-model (`nncase.simulator.k230.sc`) for the
//! instructions implemented here:
//!
//! - `g_gp_reg` is a 32-entry `u32` file; writes to `x0` are discarded.
//! - 32-bit instructions advance `pc` by 4, 16-bit instructions by 2.
//! - Branch and `JAL` targets are `pc + sign_extend(offset)`; `JALR` targets
//!   `gpr[rs] + sign_extend(offset12)`. `JAL`/`JALR` link `pc + 4`.
//! - `ADDI` sign-extends its 12-bit immediate; `LUI`/`AUIPC` shift the
//!   20-bit immediate left by 12.
//! - Shape registers pack `(n << 48) | (c << 32) | (h << 16) | w` from GPRs.
//! - `MMU_CONF` records the `(start, depth)` pair per MMU id; `MMU_SETID`
//!   replaces the bank nibble of a GPR address.
//! - CCR instructions are ordering annotations in the hardware; the C-model
//!   treats them as no-ops, and so does this interpreter (they are recorded
//!   for observability only).
//!
//! Compute instructions (L2/DM/PU/MFU/AI2D/ACT) are not implemented yet and
//! return [`Fault::Unsupported`], so a program that reaches one stops with a
//! diagnosable fault instead of hanging.

use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::OmniError;
use rhetsim_kit::security::SecurityWorld;

use rhetsim_kpu_model_api::isa::{self, Decoded};
pub use rhetsim_kpu_model_api::state::{
    ConvState, L2Config, L2LoadWConfig, MfuAct1Config, PdpState, Strides,
};
use std::fmt;

/// GP register index of the zero register.
const ZERO: usize = 0;

/// MMU item recorded by `MMU_CONF`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MmuItem {
    /// Start address (one 8-byte unit per count in the C-model dump path).
    pub start: u32,
    /// Depth in 8-byte units.
    pub depth: u32,
}

/// Why the program stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// `END` executed.
    End { pc: u32, steps: u64 },
    /// `INTR` executed; `num` is the value of the register operand.
    Interrupt { pc: u32, num: u32, steps: u64 },
    /// The program counter left `[start, end]`.
    PcOutOfRange { pc: u32, steps: u64 },
    /// The instruction budget was exhausted.
    StepLimit { pc: u32, steps: u64 },
}

impl Stop {
    /// Program counter at the stop point.
    pub fn pc(&self) -> u32 {
        match self {
            Stop::End { pc, .. }
            | Stop::Interrupt { pc, .. }
            | Stop::PcOutOfRange { pc, .. }
            | Stop::StepLimit { pc, .. } => *pc,
        }
    }

    /// Number of executed instructions.
    pub fn steps(&self) -> u64 {
        match self {
            Stop::End { steps, .. }
            | Stop::Interrupt { steps, .. }
            | Stop::PcOutOfRange { steps, .. }
            | Stop::StepLimit { steps, .. } => *steps,
        }
    }
}

/// A program fault. Faults never panic and never hang the caller.
#[derive(Debug)]
pub enum Fault {
    /// Instruction fetch or data access failed on the memory bus.
    Memory { pc: u32, error: OmniError },
    /// The opcode is not in the ISA table.
    UnknownInstruction { pc: u32, opcode: u8 },
    /// The instruction is decoded but its execution is not modeled yet.
    Unsupported { pc: u32, mnemonic: &'static str },
    /// Signed or unsigned division/remainder by zero.
    DivideByZero { pc: u32, mnemonic: &'static str },
    /// An L2 bank address is outside the modeled bank.
    L2OutOfRange { pc: u32, addr: u32, len: usize },
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Memory { pc, error } => {
                write!(f, "memory fault at pc={pc:#010x}: {error}")
            }
            Fault::UnknownInstruction { pc, opcode } => {
                write!(f, "unknown opcode {opcode:#04x} at pc={pc:#010x}")
            }
            Fault::Unsupported { pc, mnemonic } => {
                write!(f, "unsupported instruction {mnemonic} at pc={pc:#010x}")
            }
            Fault::DivideByZero { pc, mnemonic } => {
                write!(f, "division by zero ({mnemonic}) at pc={pc:#010x}")
            }
            Fault::L2OutOfRange { pc, addr, len } => {
                write!(
                    f,
                    "L2 access {addr:#010x}+{len} outside the bank at pc={pc:#010x}"
                )
            }
        }
    }
}

impl std::error::Error for Fault {}

/// Number of internal L2 banks selected by address bits [31:28].
pub const L2_BANKS: usize = 16;
/// Capacity of one L2 bank (the vendor C-model allocates 4 MiB per bank).
pub const L2_BANK_SIZE: usize = 4 << 20;

/// Interpreted GNNE machine state.
pub struct Interpreter<'a> {
    bus: &'a MemBus,
    initiator: u32,
    world: SecurityWorld,
    gpr: [u32; 32],
    shape: [u64; 8],
    ccr: [u32; 32],
    ccr_count: u32,
    mmu: [MmuItem; 16],
    pc: u32,
    l2: Vec<Vec<u8>>,
    l2_load_conf: L2Config,
    l2_store_conf: L2Config,
    l2_load_w_conf: L2LoadWConfig,
    mfu_act1: MfuAct1Config,
    conv: ConvState,
    pdp: PdpState,
    /// Raw per-element accumulators of the split-conv psum path (i32, as in
    /// the C-model) or quantized u8 values when ACT0 targets the psum.
    pub psum: Vec<i32>,
    psum_shape: Shape,
    /// `L2_LOAD_W` destination address and packed weight-row length. The
    /// `DM_LOAD_W` that consumes a block picks the row length recorded for
    /// its own address, not whichever `L2_LOAD_W` ran last.
    weight_rows: Vec<(u32, u32)>,
}

impl<'a> Interpreter<'a> {
    /// Create a VM that accesses memory through `bus` as `initiator` in `world`.
    pub fn new(bus: &'a MemBus, initiator: u32, world: SecurityWorld) -> Self {
        Self::with_l2_storage(
            bus,
            initiator,
            world,
            (0..L2_BANKS).map(|_| vec![0u8; L2_BANK_SIZE]).collect(),
        )
    }

    /// Create a VM over caller-owned L2 banks. The KPU's internal L2 is
    /// device state that persists across jobs, so the device moves its
    /// banks into each VM and takes them back after the run.
    pub fn with_l2_storage(
        bus: &'a MemBus,
        initiator: u32,
        world: SecurityWorld,
        l2: Vec<Vec<u8>>,
    ) -> Self {
        Self {
            bus,
            initiator,
            world,
            gpr: [0; 32],
            shape: [0; 8],
            ccr: [0; 32],
            ccr_count: 0,
            mmu: [MmuItem::default(); 16],
            pc: 0,
            l2,
            l2_load_conf: L2Config::default(),
            l2_store_conf: L2Config::default(),
            l2_load_w_conf: L2LoadWConfig::default(),
            mfu_act1: MfuAct1Config::default(),
            conv: ConvState::default(),
            pdp: PdpState::default(),
            psum: Vec::new(),
            psum_shape: Shape::default(),
            weight_rows: Vec::new(),
        }
    }

    /// Return the L2 banks so the device can keep them across jobs.
    pub fn into_l2(self) -> Vec<Vec<u8>> {
        self.l2
    }

    /// Current program counter.
    pub fn pc(&self) -> u32 {
        self.pc
    }

    /// Read a GPR (`x0` is always zero).
    pub fn gpr(&self, index: usize) -> u32 {
        self.gpr[index.min(31)]
    }

    /// Write a GPR (`x0` writes are discarded).
    pub fn set_gpr(&mut self, index: usize, value: u32) {
        let index = index.min(31);
        if index != ZERO {
            self.gpr[index] = value;
        }
    }

    /// Shape register value (packed `n/c/h/w`).
    pub fn shape(&self, index: usize) -> u64 {
        self.shape[index.min(7)]
    }

    /// MMU item recorded by `MMU_CONF`.
    pub fn mmu(&self, index: usize) -> MmuItem {
        self.mmu[index.min(15)]
    }

    /// CCR value (`CCR_SET`/`CCR_CLR` bookkeeping).
    pub fn ccr(&self, index: usize) -> u32 {
        self.ccr[index.min(31)]
    }

    /// Number of CCRs declared by the last `CCR_DECL`.
    pub fn ccr_count(&self) -> u32 {
        self.ccr_count
    }

    /// Run the program at `[start_pc, end_pc]` (both inclusive, byte
    /// addresses) until it stops, faults, or `max_steps` instructions have
    /// executed.
    pub fn run(&mut self, start_pc: u32, end_pc: u32, max_steps: u64) -> Result<Stop, Fault> {
        self.pc = start_pc;
        let mut steps = 0u64;
        loop {
            if steps >= max_steps {
                return Ok(Stop::StepLimit { pc: self.pc, steps });
            }
            if self.pc < start_pc || self.pc > end_pc {
                return Ok(Stop::PcOutOfRange { pc: self.pc, steps });
            }
            let (insn, used) = self.fetch(self.pc)?;
            steps += 1;
            if let Some(stop) = self.execute(&insn, used, steps)? {
                return Ok(stop);
            }
        }
    }

    /// Read `len` bytes from the KPU's internal L2 at a banked address.
    /// Current raw psum buffer (i32 per element, row-major per channel).
    pub fn psum(&self) -> &[i32] {
        &self.psum
    }

    pub fn l2_read(&self, addr: u32, len: usize) -> Result<&[u8], Fault> {
        let bank = (addr >> 28) as usize;
        let offset = (addr & 0x0fff_ffff) as usize;
        let end = offset.checked_add(len).ok_or(Fault::L2OutOfRange {
            pc: self.pc,
            addr,
            len,
        })?;
        self.l2
            .get(bank)
            .and_then(|data| data.get(offset..end))
            .ok_or(Fault::L2OutOfRange {
                pc: self.pc,
                addr,
                len,
            })
    }

    /// Write bytes into the KPU internal (banked) memory.
    pub fn l2_write(&mut self, addr: u32, data: &[u8]) -> Result<(), Fault> {
        let bank = (addr >> 28) as usize;
        let offset = (addr & 0x0fff_ffff) as usize;
        let end = offset.checked_add(data.len()).ok_or(Fault::L2OutOfRange {
            pc: self.pc,
            addr,
            len: data.len(),
        })?;
        let slot = self
            .l2
            .get_mut(bank)
            .and_then(|bank| bank.get_mut(offset..end))
            .ok_or(Fault::L2OutOfRange {
                pc: self.pc,
                addr,
                len: data.len(),
            })?;
        slot.copy_from_slice(data);
        Ok(())
    }

    /// Transfer one tensor between DDR (through the bus) and the internal
    /// L2 banks using the `L2_LOAD_CONF`/`L2_STORE_CONF` stride and datatype
    /// rules.
    fn l2_transfer(
        &mut self,
        l2_addr: u32,
        ddr_addr: u32,
        shape: Shape,
        cfg: L2Config,
        load: bool,
    ) -> Result<(), Fault> {
        if shape.n == 0 || shape.c == 0 || shape.h == 0 || shape.w == 0 {
            return Ok(());
        }
        // The vendor C-model uses one-byte elements for i8 and two-byte
        // elements otherwise; f32->f16 loads read four-byte elements.
        let convert = cfg.l2_datatype == 1 && cfg.ddr_datatype == 2;
        let element = if cfg.l2_datatype == 0 { 1u32 } else { 2u32 };
        let src_element = if load && convert { 4 } else { element };
        let dst_element = if !load && convert { 4 } else { element };
        let row_bytes = shape.w * element;
        // Packed stride fields are dimension counts, not element strides:
        // the C-model derives the row/channel/batch strides as cumulative
        // products (row = rh, channel = rc*rh, batch = rn*rc*rh).
        let (src_n, src_c, src_h) = cfg.stride_s.element_strides();
        let (dst_n, dst_c, dst_h) = cfg.stride_d.element_strides();
        for n in 0..u64::from(shape.n) {
            for c in 0..u64::from(shape.c) {
                for h in 0..u64::from(shape.h) {
                    let src_off = n * src_n + c * src_c + h * src_h;
                    let dst_off = n * dst_n + c * dst_c + h * dst_h;
                    if load && convert {
                        let src = u64::from(ddr_addr) + src_off * 4;
                        let bytes = self.read_mem_u64(src, row_bytes as usize * 2)?;
                        let mut out = vec![0u8; row_bytes as usize];
                        for i in 0..shape.w as usize {
                            let value = f32::from_le_bytes([
                                bytes[i * 4],
                                bytes[i * 4 + 1],
                                bytes[i * 4 + 2],
                                bytes[i * 4 + 3],
                            ]);
                            out[i * 2..i * 2 + 2].copy_from_slice(&f32_to_f16(value).to_le_bytes());
                        }
                        let dst = u64::from(l2_addr) + dst_off * 2;
                        let dst = self.checked_addr(dst, out.len())?;
                        self.l2_write(dst, &out)?;
                    } else if !load && convert {
                        let src = u64::from(l2_addr) + src_off * 2;
                        let src = self.checked_addr(src, row_bytes as usize)?;
                        let bytes = self.l2_read(src, row_bytes as usize)?.to_vec();
                        let mut out = vec![0u8; row_bytes as usize * 2];
                        for i in 0..shape.w as usize {
                            let value = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
                            out[i * 4..i * 4 + 4].copy_from_slice(&f16_to_f32(value).to_le_bytes());
                        }
                        let dst = u64::from(ddr_addr) + dst_off * 4;
                        let dst = self.checked_addr(dst, out.len())?;
                        self.write_mem(dst, &out)?;
                    } else if load {
                        let src = u64::from(ddr_addr) + src_off * u64::from(src_element);
                        let bytes = self.read_mem_u64(src, row_bytes as usize)?;
                        let dst = u64::from(l2_addr) + dst_off * u64::from(dst_element);
                        let dst = self.checked_addr(dst, bytes.len())?;
                        self.l2_write(dst, &bytes)?;
                    } else {
                        let src = u64::from(l2_addr) + src_off * u64::from(src_element);
                        let src = self.checked_addr(src, row_bytes as usize)?;
                        let bytes = self.l2_read(src, row_bytes as usize)?.to_vec();
                        let dst = u64::from(ddr_addr) + dst_off * u64::from(dst_element);
                        let dst = self.checked_addr(dst, bytes.len())?;
                        self.write_mem(dst, &bytes)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Copy a weight block from DDR into L2 with the `L2_LOAD_W_CONF`
    /// layout transform. Only the uncompressed fp16/i8/fp32 paths are
    /// modeled for now.
    fn l2_load_weights(
        &mut self,
        l2_addr: u32,
        ddr_addr: u32,
        valid_c_num: u32,
        cfg: L2LoadWConfig,
    ) -> Result<(), Fault> {
        if cfg.enable_decompress || cfg.ddr_datatype == 3 || cfg.ddr_datatype == 4 {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "L2_LOAD_W (compressed)",
            });
        }
        let element = match cfg.ddr_datatype {
            0 => 1u32,
            1 | 5 => 2,
            2 => 4,
            _ => {
                return Err(Fault::Unsupported {
                    pc: self.pc,
                    mnemonic: "L2_LOAD_W (datatype)",
                })
            }
        };
        let len = cfg.len_decompressed;
        if len == 0 {
            return Ok(());
        }
        let temp = self.read_mem_u64(u64::from(ddr_addr), (len * element) as usize)?;
        let l2_element = if cfg.l2_datatype == 0 { 1usize } else { 2 };
        let convert = cfg.l2_datatype == 1 && cfg.ddr_datatype == 2;
        let group = valid_c_num + 1;
        // The vendor transform writes each element at its 24-byte-row slot
        // and leaves the gaps in the destination untouched, so start from
        // whatever the L2 already holds.
        let last_index = (len - 1) / group * 24 + (len - 1) % group;
        let mut out = self
            .l2_read(l2_addr, (last_index as usize + 1) * l2_element)?
            .to_vec();
        for i in 0..len {
            let index = (i / group) * 24 + (i % group);
            let offset = index as usize * l2_element;
            if convert {
                let value = f32::from_le_bytes([
                    temp[i as usize * 4],
                    temp[i as usize * 4 + 1],
                    temp[i as usize * 4 + 2],
                    temp[i as usize * 4 + 3],
                ]);
                out[offset..offset + 2].copy_from_slice(&f32_to_f16(value).to_le_bytes());
            } else if cfg.l2_datatype == 0 {
                out[offset] = temp[i as usize];
            } else {
                let at = i as usize * 2;
                out[offset..offset + 2].copy_from_slice(&temp[at..at + 2]);
            }
        }
        self.l2_write(l2_addr, &out)
    }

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
        match deq_type {
            0 => {
                let at = base.wrapping_add(index * 2);
                let xb = self.l2_read(at, 2)?;
                Ok(f16_to_f32(u16::from_le_bytes([xb[0], xb[1]])))
            }
            _ => {
                let at = base.wrapping_add(index * element);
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
    fn mfu_act1_compute(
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
        let shape = unpack_shape(cfg.dest_shape);
        let len = if cfg.dest_len != 0 {
            cfg.dest_len
        } else {
            shape.n * shape.c * shape.h * shape.w
        };
        if len == 0 {
            return Ok(());
        }
        let plane = u64::from(shape.h) * u64::from(shape.w);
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
        let mut out = vec![0u8; len as usize * out_element];
        for i in 0..u64::from(len) {
            let channel = if shape.c > 1 {
                (i / plane) % channels
            } else {
                0
            };
            let block_addr = arg.wrapping_add((channel as u32) * 14);
            let block = self.l2_read(block_addr, 14)?;
            let mut params = [0f32; 7];
            for (k, slot) in params.iter_mut().enumerate() {
                *slot = f16_to_f32(u16::from_le_bytes([block[k * 2], block[k * 2 + 1]]));
            }
            // Dequantize the source element to fp16. Integer sources are
            // converted with a single fp16 rounding, scaled by 2^-shift and
            // the per-instruction scale, mirroring MFU::dequant_new.
            let src_at = source_index(i);
            let x = self.mfu_dequantize(
                src,
                src_at as u32,
                deq_type,
                deq_scale,
                deq_shift,
                src_element,
            )?;
            let x = if has_src2 {
                let second = self.mfu_dequantize(
                    src2,
                    src_at as u32,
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
                    out[i as usize] = rounded.clamp(0.0, 255.0) as u8;
                }
                2 => {
                    let rounded = if y.is_nan() { 0.0 } else { y.round_ties_even() };
                    out[i as usize] = rounded.clamp(-127.0, 127.0) as i8 as u8;
                }
                0 => {
                    out[i as usize * 2..i as usize * 2 + 2].copy_from_slice(&bits.to_le_bytes());
                }
                _ => {
                    let rounded = if y.is_nan() { 0.0 } else { y.round_ties_even() };
                    let quantized = rounded.clamp(-32767.0, 32767.0) as i16;
                    out[i as usize * 2..i as usize * 2 + 2]
                        .copy_from_slice(&quantized.to_le_bytes());
                }
            }
        }
        self.l2_write(dst, &out)
    }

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

    fn checked_addr(&self, addr: u64, len: usize) -> Result<u32, Fault> {
        let end = addr + len as u64;
        if end > u64::from(u32::MAX) + 1 {
            return Err(Fault::L2OutOfRange {
                pc: self.pc,
                addr: addr as u32,
                len,
            });
        }
        Ok(addr as u32)
    }

    fn read_mem_u64(&self, addr: u64, len: usize) -> Result<Vec<u8>, Fault> {
        self.bus
            .read_bytes(addr, len, self.initiator, self.world)
            .map_err(|error| Fault::Memory { pc: self.pc, error })
    }

    fn fetch(&self, pc: u32) -> Result<(Decoded, usize), Fault> {
        let half = self.read_u16(pc)?;
        let opcode = (half & 0x7f) as u8;
        let len = if isa::is_16bit(opcode) { 2 } else { 4 };
        let bytes = self.read_mem(pc, len)?;
        isa::decode(&bytes, 0).ok_or(Fault::UnknownInstruction { pc, opcode })
    }

    fn read_mem(&self, addr: u32, len: usize) -> Result<Vec<u8>, Fault> {
        self.bus
            .read_bytes(u64::from(addr), len, self.initiator, self.world)
            .map_err(|error| Fault::Memory { pc: self.pc, error })
    }

    fn read_u16(&self, addr: u32) -> Result<u16, Fault> {
        let bytes = self.read_mem(addr, 2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn write_mem(&self, addr: u32, data: &[u8]) -> Result<(), Fault> {
        self.bus
            .write_bytes(u64::from(addr), data, self.initiator, self.world)
            .map_err(|error| Fault::Memory { pc: self.pc, error })
    }

    /// Field value by name; 0 when the instruction has no such field, so
    /// callers can extract fields shared by several formats without
    /// branching.
    fn value(&self, insn: &Decoded, name: &str) -> u32 {
        insn.value(name).unwrap_or(0)
    }

    /// Execute one decoded instruction. Returns a stop reason when the
    /// instruction ends the program, otherwise advances `pc`.
    fn execute(&mut self, insn: &Decoded, used: usize, steps: u64) -> Result<Option<Stop>, Fault> {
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
                self.conv.weight_group = valid_c_num + 1;
                if let Some(slot) = self
                    .weight_rows
                    .iter_mut()
                    .find(|(addr, _)| *addr == l2_addr)
                {
                    slot.1 = valid_c_num + 1;
                } else {
                    self.weight_rows.push((l2_addr, valid_c_num + 1));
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

/// Tensor dimensions packed in a shape register.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shape {
    pub n: u32,
    pub c: u32,
    pub h: u32,
    pub w: u32,
}

/// Unpack `SS_PACK_SHAPE` (`n << 48 | c << 32 | h << 16 | w`).
fn unpack_shape(value: u64) -> Shape {
    Shape {
        n: ((value >> 48) & 0xffff) as u32,
        c: ((value >> 32) & 0xffff) as u32,
        h: ((value >> 16) & 0xffff) as u32,
        w: (value & 0xffff) as u32,
    }
}

/// Unpack `SS_PACK_STRIDE` (`n << 32 | c << 16 | h`).
fn strides(value: u64) -> Strides {
    Strides {
        n: ((value >> 32) & 0xffff) as u32,
        c: ((value >> 16) & 0xffff) as u32,
        h: (value & 0xffff) as u32,
    }
}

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
fn act0_quantize(acc: i64, shift: u32, params: &[f32; 7]) -> u16 {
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

/// Sign-extend the low `bits` of `value`.
fn sign_extend(value: u32, bits: u32) -> u32 {
    let shift = 32 - bits;
    (((value << shift) as i32) >> shift) as u32
}
