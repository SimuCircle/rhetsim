//! Streaming Multiprocessor — SIMT execution with RV64I hart array.

use crate::vram_ctrl::GpgpuVram;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_riscv_isa::{decode, Instruction};
use std::sync::Arc;

pub const DEFAULT_WARP_SIZE: usize = 4;
pub const DEFAULT_NUM_SMS: usize = 2;

pub struct SimtHart {
    pub regs: [u64; 32],
    pc: u64,
    halted: bool,
    /// Bytes touched by load/store instructions (analytical model input).
    mem_bytes: u64,
}

impl SimtHart {
    pub fn new(pc: u64, thread_id: u32, block_id: u32, block_dim: u32, grid_dim: u32) -> Self {
        let mut hart = Self {
            regs: [0; 32],
            pc,
            halted: false,
            mem_bytes: 0,
        };
        hart.regs[10] = thread_id as u64;
        hart.regs[11] = block_id as u64;
        hart.regs[12] = block_dim as u64;
        hart.regs[13] = grid_dim as u64;
        hart
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    pub fn mem_bytes(&self) -> u64 {
        self.mem_bytes
    }

    fn set_rd(&mut self, rd: u8, val: u64) {
        if rd != 0 {
            self.regs[rd as usize] = val;
        }
    }
}

pub struct Warp {
    pub threads: Vec<SimtHart>,
}

impl Warp {
    pub fn new(threads: Vec<SimtHart>) -> Self {
        Self { threads }
    }

    pub fn is_complete(&self) -> bool {
        self.threads.iter().all(|t| t.halted)
    }
}

pub struct StreamingMultiprocessor {
    pub id: u32,
    pub warps: Vec<Warp>,
    vram: Arc<GpgpuVram>,
    current_warp: usize,
}

impl StreamingMultiprocessor {
    pub fn new(id: u32, vram: Arc<GpgpuVram>) -> Self {
        Self {
            id,
            warps: Vec::new(),
            vram,
            current_warp: 0,
        }
    }

    pub fn add_warp(&mut self, warp: Warp) {
        self.warps.push(warp);
    }

    pub fn is_done(&self) -> bool {
        self.warps.is_empty() || self.warps.iter().all(|w| w.is_complete())
    }

    /// Total bytes touched by load/store instructions across all threads.
    pub fn mem_bytes(&self) -> u64 {
        self.warps
            .iter()
            .flat_map(|warp| warp.threads.iter())
            .map(SimtHart::mem_bytes)
            .sum()
    }

    pub fn step(&mut self) -> u64 {
        if self.warps.is_empty() || self.is_done() {
            return 0;
        }

        let num_warps = self.warps.len();
        for _ in 0..num_warps {
            let idx = self.current_warp % num_warps;
            self.current_warp = (self.current_warp + 1) % num_warps;

            if !self.warps[idx].is_complete() {
                for t in 0..self.warps[idx].threads.len() {
                    if !self.warps[idx].threads[t].halted {
                        Self::step_thread(&self.vram, &mut self.warps[idx].threads[t]);
                    }
                }
                return 1;
            }
        }
        0
    }

    fn step_thread(vram: &GpgpuVram, hart: &mut SimtHart) {
        let raw = match vram.read(hart.pc, MemAccessSize::U32) {
            Ok(val) => val as u32,
            Err(_) => {
                hart.halted = true;
                return;
            }
        };

        if raw == 0 {
            hart.halted = true;
            return;
        }

        let insn = decode(raw);
        Self::execute(vram, hart, insn);
        hart.regs[0] = 0;
    }

    fn vram_read(vram: &GpgpuVram, addr: u64, size: usize) -> u64 {
        let access = match size {
            1 => MemAccessSize::U8,
            2 => MemAccessSize::U16,
            4 => MemAccessSize::U32,
            8 => MemAccessSize::U64,
            _ => MemAccessSize::U8,
        };
        vram.read(addr, access).unwrap_or(0)
    }

    fn vram_write(vram: &GpgpuVram, addr: u64, size: usize, val: u64) {
        let access = match size {
            1 => MemAccessSize::U8,
            2 => MemAccessSize::U16,
            4 => MemAccessSize::U32,
            8 => MemAccessSize::U64,
            _ => MemAccessSize::U8,
        };
        let _ = vram.write(addr, access, val);
    }

    fn execute(vram: &GpgpuVram, hart: &mut SimtHart, insn: Instruction) {
        match insn {
            Instruction::Lui { rd, imm } => {
                hart.set_rd(rd, imm as u64);
                hart.pc += 4;
            }
            Instruction::Auipc { rd, imm } => {
                hart.set_rd(rd, hart.pc.wrapping_add(imm as u64));
                hart.pc += 4;
            }
            Instruction::Jal { rd, offset } => {
                hart.set_rd(rd, hart.pc + 4);
                hart.pc = hart.pc.wrapping_add(offset as u64);
            }
            Instruction::Jalr { rd, rs1, offset } => {
                let target = (hart.regs[rs1 as usize].wrapping_add(offset as u64)) & !1;
                hart.set_rd(rd, hart.pc + 4);
                hart.pc = target;
            }
            Instruction::Branch {
                funct3,
                rs1,
                rs2,
                offset,
            } => {
                let a = hart.regs[rs1 as usize];
                let b = hart.regs[rs2 as usize];
                let taken = match funct3 {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i64) < (b as i64),
                    5 => (a as i64) >= (b as i64),
                    6 => a < b,
                    7 => a >= b,
                    _ => false,
                };
                if taken {
                    hart.pc = hart.pc.wrapping_add(offset as u64);
                } else {
                    hart.pc += 4;
                }
            }
            Instruction::Load {
                funct3,
                rd,
                rs1,
                offset,
            } => {
                let addr = hart.regs[rs1 as usize].wrapping_add(offset as u64);
                let val = match funct3 {
                    0 => Self::vram_read(vram, addr, 1) as i8 as i64 as u64,
                    1 => Self::vram_read(vram, addr, 2) as i16 as i64 as u64,
                    2 => Self::vram_read(vram, addr, 4) as i32 as i64 as u64,
                    3 => Self::vram_read(vram, addr, 8),
                    4 => Self::vram_read(vram, addr, 1),
                    5 => Self::vram_read(vram, addr, 2),
                    6 => Self::vram_read(vram, addr, 4),
                    _ => 0,
                };
                hart.mem_bytes = hart.mem_bytes.saturating_add(match funct3 {
                    0 | 4 => 1,
                    1 | 5 => 2,
                    2 | 6 => 4,
                    3 => 8,
                    _ => 0,
                });
                hart.set_rd(rd, val);
                hart.pc += 4;
            }
            Instruction::Store {
                funct3,
                rs1,
                rs2,
                offset,
            } => {
                let addr = hart.regs[rs1 as usize].wrapping_add(offset as u64);
                let val = hart.regs[rs2 as usize];
                match funct3 {
                    0 => Self::vram_write(vram, addr, 1, val),
                    1 => Self::vram_write(vram, addr, 2, val),
                    2 => Self::vram_write(vram, addr, 4, val),
                    3 => Self::vram_write(vram, addr, 8, val),
                    _ => {}
                }
                hart.mem_bytes = hart.mem_bytes.saturating_add(match funct3 {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 8,
                    _ => 0,
                });
                hart.pc += 4;
            }
            Instruction::OpImm {
                funct3,
                rd,
                rs1,
                imm,
                funct7,
            } => {
                let src = hart.regs[rs1 as usize];
                let shamt = (imm as u64) & 0x3F;
                let val = match funct3 {
                    0 => src.wrapping_add(imm as u64),
                    1 => src << shamt,
                    2 => ((src as i64) < imm) as u64,
                    3 => (src < (imm as u64)) as u64,
                    4 => src ^ (imm as u64),
                    5 => {
                        if funct7 & 0x20 != 0 {
                            ((src as i64) >> shamt) as u64
                        } else {
                            src >> shamt
                        }
                    }
                    6 => src | (imm as u64),
                    7 => src & (imm as u64),
                    _ => 0,
                };
                hart.set_rd(rd, val);
                hart.pc += 4;
            }
            Instruction::Op {
                funct3,
                funct7,
                rd,
                rs1,
                rs2,
            } => {
                let a = hart.regs[rs1 as usize];
                let b = hart.regs[rs2 as usize];
                let val = if funct7 == 0x01 {
                    match funct3 {
                        0 => a.wrapping_mul(b),
                        1 => ((a as i64 as i128).wrapping_mul(b as i64 as i128) >> 64) as u64,
                        2 => {
                            let sa = a as i64 as i128;
                            let ub = b as u128 as i128;
                            (sa.wrapping_mul(ub) >> 64) as u64
                        }
                        3 => ((a as u128).wrapping_mul(b as u128) >> 64) as u64,
                        4 => {
                            let (sa, sb) = (a as i64, b as i64);
                            if sb == 0 {
                                u64::MAX
                            } else if sa == i64::MIN && sb == -1 {
                                sa as u64
                            } else {
                                sa.wrapping_div(sb) as u64
                            }
                        }
                        5 => a.checked_div(b).unwrap_or(u64::MAX),
                        6 => {
                            let (sa, sb) = (a as i64, b as i64);
                            if sb == 0 {
                                a
                            } else if sa == i64::MIN && sb == -1 {
                                0
                            } else {
                                sa.wrapping_rem(sb) as u64
                            }
                        }
                        7 => {
                            if b == 0 {
                                a
                            } else {
                                a % b
                            }
                        }
                        _ => 0,
                    }
                } else {
                    match (funct3, funct7) {
                        (0, 0x00) => a.wrapping_add(b),
                        (0, 0x20) => a.wrapping_sub(b),
                        (1, 0x00) => a << (b & 0x3F),
                        (2, 0x00) => ((a as i64) < (b as i64)) as u64,
                        (3, 0x00) => (a < b) as u64,
                        (4, 0x00) => a ^ b,
                        (5, 0x00) => a >> (b & 0x3F),
                        (5, 0x20) => ((a as i64) >> (b & 0x3F)) as u64,
                        (6, 0x00) => a | b,
                        (7, 0x00) => a & b,
                        _ => 0,
                    }
                };
                hart.set_rd(rd, val);
                hart.pc += 4;
            }
            Instruction::OpImm32 {
                funct3,
                rd,
                rs1,
                imm,
                funct7,
            } => {
                let src = hart.regs[rs1 as usize] as u32;
                let shamt = (imm as u32) & 0x1F;
                let val = match funct3 {
                    0 => src.wrapping_add(imm as u32),
                    1 => src << shamt,
                    5 => {
                        if funct7 & 0x20 != 0 {
                            ((src as i32) >> shamt) as u32
                        } else {
                            src >> shamt
                        }
                    }
                    _ => 0,
                };
                hart.set_rd(rd, val as i32 as i64 as u64);
                hart.pc += 4;
            }
            Instruction::Op32 {
                funct3,
                funct7,
                rd,
                rs1,
                rs2,
            } => {
                let a = hart.regs[rs1 as usize] as u32;
                let b = hart.regs[rs2 as usize] as u32;
                let val = if funct7 == 0x01 {
                    match funct3 {
                        0 => a.wrapping_mul(b),
                        4 => {
                            let (sa, sb) = (a as i32, b as i32);
                            if sb == 0 {
                                u32::MAX
                            } else if sa == i32::MIN && sb == -1 {
                                sa as u32
                            } else {
                                sa.wrapping_div(sb) as u32
                            }
                        }
                        5 => a.checked_div(b).unwrap_or(u32::MAX),
                        6 => {
                            let (sa, sb) = (a as i32, b as i32);
                            if sb == 0 {
                                a
                            } else if sa == i32::MIN && sb == -1 {
                                0
                            } else {
                                sa.wrapping_rem(sb) as u32
                            }
                        }
                        7 => {
                            if b == 0 {
                                a
                            } else {
                                a % b
                            }
                        }
                        _ => 0,
                    }
                } else {
                    match (funct3, funct7) {
                        (0, 0x00) => a.wrapping_add(b),
                        (0, 0x20) => a.wrapping_sub(b),
                        (1, 0x00) => a << (b & 0x1F),
                        (5, 0x00) => a >> (b & 0x1F),
                        (5, 0x20) => ((a as i32) >> (b & 0x1F)) as u32,
                        _ => 0,
                    }
                };
                hart.set_rd(rd, val as i32 as i64 as u64);
                hart.pc += 4;
            }
            Instruction::Fence => {
                hart.pc += 4;
            }
            Instruction::Ecall | Instruction::Ebreak => {
                hart.halted = true;
            }
            _ => {
                hart.halted = true;
            }
        }
    }
}
