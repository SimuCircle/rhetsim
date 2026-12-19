//! AArch64 CPU — core integer interpreter

use crate::decode::{decode, Cond, Instruction, ShiftType, WriteBack};
use crate::frontend::sysreg::{
    SYSREG_DAIF, SYSREG_ELR_EL1, SYSREG_ICC_BPR1, SYSREG_ICC_EOIR1, SYSREG_ICC_IAR1,
    SYSREG_ICC_IGRPEN1, SYSREG_ICC_PMR, SYSREG_NZCV, SYSREG_SPSR_EL1, SYSREG_VBAR_EL1,
};
use crate::frontend::{ArmHelperContext, ArmJitEngine, ArmJitState, EXIT_SVC};
use rhetsim_arm_intc_api::ArmGic;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::{Unit, UnitCaps, UnitId};
use std::sync::Arc;

enum MemBackend {
    Flat { memory: Vec<u8> },
    Bus { bus: Arc<MemBus> },
}

pub struct ArmCpu {
    id: UnitId,
    regs: [u64; 31], // X0-X30
    sp: u64,
    pc: u64,
    nzcv: u32, // bits [31:28] = N,Z,C,V
    daif: u32, // bits [9:6] = D,A,I,F
    vbar_el1: u64,
    elr_el1: u64,
    spsr_el1: u64,
    halted: bool,
    mem_base: u64,
    insn_count: u64,
    backend: MemBackend,
    gic: Option<Arc<dyn ArmGic>>,
    cpu_id: usize,
    jit: Option<ArmJitEngine>,
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn default_jit() -> Option<ArmJitEngine> {
    Some(ArmJitEngine::new())
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn default_jit() -> Option<ArmJitEngine> {
    None
}

impl ArmCpu {
    pub fn new(id: &str, mem_size: usize, mem_base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            regs: [0; 31],
            sp: mem_base + mem_size as u64,
            pc: mem_base,
            nzcv: 0,
            daif: 0,
            vbar_el1: 0,
            elr_el1: 0,
            spsr_el1: 0,
            halted: false,
            mem_base,
            insn_count: 0,
            backend: MemBackend::Flat {
                memory: vec![0u8; mem_size],
            },
            gic: None,
            cpu_id: 0,
            jit: default_jit(),
        }
    }

    pub fn with_bus(id: &str, bus: Arc<MemBus>, mem_base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            regs: [0; 31],
            sp: 0,
            pc: mem_base,
            nzcv: 0,
            daif: 0,
            vbar_el1: 0,
            elr_el1: 0,
            spsr_el1: 0,
            halted: false,
            mem_base,
            insn_count: 0,
            backend: MemBackend::Bus { bus },
            gic: None,
            cpu_id: 0,
            jit: default_jit(),
        }
    }

    pub fn attach_gic(&mut self, gic: Arc<dyn ArmGic>, cpu_id: usize) {
        self.gic = Some(gic);
        self.cpu_id = cpu_id;
    }

    pub fn load_binary(&mut self, data: &[u8], offset: u64) {
        match &mut self.backend {
            MemBackend::Flat { memory } => {
                let start = offset as usize;
                let end = start + data.len();
                if end <= memory.len() {
                    memory[start..end].copy_from_slice(data);
                }
            }
            MemBackend::Bus { bus } => {
                let addr = self.mem_base + offset;
                for (i, &byte) in data.iter().enumerate() {
                    let _ = bus.write(
                        addr + i as u64,
                        MemAccessSize::U8,
                        byte as u64,
                        0,
                        SecurityWorld::Normal,
                    );
                }
            }
        }
    }

    pub fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
    }
    pub fn set_sp(&mut self, sp: u64) {
        self.sp = sp;
    }

    pub fn set_jit_enabled(&mut self, enabled: bool) {
        if enabled {
            if self.jit.is_none() {
                self.jit = default_jit();
            }
        } else {
            self.jit = None;
        }
    }

    pub fn set_jit_hot_threshold(&mut self, threshold: u32) {
        if let Some(jit) = self.jit.as_mut() {
            jit.set_hot_threshold(threshold);
        }
    }

    /// (compiled blocks, block executions, invalidations) when the JIT is on.
    pub fn jit_stats(&self) -> Option<(u64, u64, u64)> {
        self.jit.as_ref().map(|jit| jit.stats())
    }
    pub fn pc(&self) -> u64 {
        self.pc
    }
    pub fn sp(&self) -> u64 {
        self.sp
    }
    pub fn reg(&self, idx: usize) -> u64 {
        self.regs[idx]
    }
    pub fn nzcv(&self) -> u32 {
        self.nzcv
    }
    pub fn read_memory(&self, addr: u64, size: usize) -> u64 {
        self.mem_read(addr, size)
    }
    pub fn is_halted(&self) -> bool {
        self.halted
    }
    pub fn insn_count(&self) -> u64 {
        self.insn_count
    }

    fn read_gpr(&self, r: u8) -> u64 {
        if r == 31 {
            0
        } else {
            self.regs[r as usize]
        }
    }

    fn read_gpr_or_sp(&self, r: u8) -> u64 {
        if r == 31 {
            self.sp
        } else {
            self.regs[r as usize]
        }
    }

    fn write_gpr(&mut self, r: u8, val: u64) {
        if r < 31 {
            self.regs[r as usize] = val;
        }
    }

    fn write_gpr_or_sp(&mut self, r: u8, val: u64) {
        if r == 31 {
            self.sp = val;
        } else {
            self.regs[r as usize] = val;
        }
    }

    pub fn mem_read(&self, addr: u64, size: usize) -> u64 {
        match &self.backend {
            MemBackend::Flat { memory } => {
                let Some(mem_end) = self.mem_base.checked_add(memory.len() as u64) else {
                    return 0;
                };
                let Some(end) = addr.checked_add(size as u64) else {
                    return 0;
                };
                if addr >= self.mem_base && end <= mem_end {
                    let off = (addr - self.mem_base) as usize;
                    let mut val = 0u64;
                    for i in 0..size {
                        val |= (memory[off + i] as u64) << (i * 8);
                    }
                    val
                } else {
                    0
                }
            }
            MemBackend::Bus { bus } => {
                let access_size = match size {
                    1 => MemAccessSize::U8,
                    2 => MemAccessSize::U16,
                    4 => MemAccessSize::U32,
                    8 => MemAccessSize::U64,
                    _ => MemAccessSize::U8,
                };
                bus.read(addr, access_size, 0, SecurityWorld::Normal)
                    .unwrap_or(0)
            }
        }
    }

    pub fn mem_write(&mut self, addr: u64, size: usize, val: u64) {
        match &mut self.backend {
            MemBackend::Flat { memory } => {
                let Some(mem_end) = self.mem_base.checked_add(memory.len() as u64) else {
                    return;
                };
                let Some(end) = addr.checked_add(size as u64) else {
                    return;
                };
                if addr >= self.mem_base && end <= mem_end {
                    let off = (addr - self.mem_base) as usize;
                    for i in 0..size {
                        memory[off + i] = (val >> (i * 8)) as u8;
                    }
                }
            }
            MemBackend::Bus { bus } => {
                let access_size = match size {
                    1 => MemAccessSize::U8,
                    2 => MemAccessSize::U16,
                    4 => MemAccessSize::U32,
                    8 => MemAccessSize::U64,
                    _ => MemAccessSize::U8,
                };
                let _ = bus.write(addr, access_size, val, 0, SecurityWorld::Normal);
            }
        }
    }

    fn apply_shift(val: u64, shift: ShiftType, amount: u8, width: u32) -> u64 {
        let amount = amount as u32 % width;
        match shift {
            ShiftType::Lsl => val << amount,
            ShiftType::Lsr => val >> amount,
            ShiftType::Asr => ((val as i64) >> amount) as u64,
            ShiftType::Ror => val.rotate_right(amount),
        }
    }

    fn set_nzcv_add(&mut self, a: u64, b: u64, result: u64, sf: bool) {
        let (n, z, c, v) = if sf {
            let n = (result >> 63) & 1;
            let z = (result == 0) as u64;
            let c = (result < a) as u64;
            let v = (((a ^ !b) & (a ^ result)) >> 63) & 1;
            (n, z, c, v)
        } else {
            let a32 = a as u32;
            let b32 = b as u32;
            let r32 = result as u32;
            let n = ((r32 >> 31) & 1) as u64;
            let z = (r32 == 0) as u64;
            let c = ((a32 as u64) + (b32 as u64) > 0xFFFF_FFFF) as u64;
            let v = ((((a32 ^ !b32) & (a32 ^ r32)) >> 31) & 1) as u64;
            (n, z, c, v)
        };
        self.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
    }

    fn set_nzcv_sub(&mut self, a: u64, b: u64, result: u64, sf: bool) {
        let (n, z, c, v) = if sf {
            let n = (result >> 63) & 1;
            let z = (result == 0) as u64;
            let c = (a >= b) as u64;
            let v = (((a ^ b) & (a ^ result)) >> 63) & 1;
            (n, z, c, v)
        } else {
            let a32 = a as u32;
            let b32 = b as u32;
            let r32 = result as u32;
            let n = ((r32 >> 31) & 1) as u64;
            let z = (r32 == 0) as u64;
            let c = (a32 >= b32) as u64;
            let v = ((((a32 ^ b32) & (a32 ^ r32)) >> 31) & 1) as u64;
            (n, z, c, v)
        };
        self.nzcv = ((n << 3 | z << 2 | c << 1 | v) << 28) as u32;
    }

    fn set_nzcv_logic(&mut self, result: u64, sf: bool) {
        let (n, z) = if sf {
            (((result >> 63) & 1), (result == 0) as u64)
        } else {
            (
                (((result as u32) >> 31) & 1) as u64,
                (result as u32 == 0) as u64,
            )
        };
        self.nzcv = ((n << 3 | z << 2) << 28) as u32;
    }

    fn cond_holds(&self, cond: Cond) -> bool {
        let n = (self.nzcv >> 31) & 1 != 0;
        let z = (self.nzcv >> 30) & 1 != 0;
        let c = (self.nzcv >> 29) & 1 != 0;
        let v = (self.nzcv >> 28) & 1 != 0;
        match cond {
            Cond::Eq => z,
            Cond::Ne => !z,
            Cond::Cs => c,
            Cond::Cc => !c,
            Cond::Mi => n,
            Cond::Pl => !n,
            Cond::Vs => v,
            Cond::Vc => !v,
            Cond::Hi => c && !z,
            Cond::Ls => !c || z,
            Cond::Ge => n == v,
            Cond::Lt => n != v,
            Cond::Gt => !z && n == v,
            Cond::Le => z || n != v,
            Cond::Al | Cond::Nv => true,
        }
    }

    fn trunc32(val: u64) -> u64 {
        val & 0xFFFF_FFFF
    }

    fn check_interrupt(&mut self) -> bool {
        if self.daif & (1 << 7) != 0 {
            return false;
        }
        if let Some(ref gic) = self.gic {
            if gic.pending_irq(self.cpu_id).is_some() {
                self.elr_el1 = self.pc;
                self.spsr_el1 = (self.nzcv as u64) | (self.daif as u64);
                self.daif |= 1 << 7;
                self.pc = self.vbar_el1 + 0x480;
                return true;
            }
        }
        false
    }

    fn step(&mut self) {
        if self.check_interrupt() {
            self.insn_count += 1;
            return;
        }
        let raw = self.mem_read(self.pc, 4) as u32;
        if raw == 0 {
            self.halted = true;
            return;
        }
        let insn = decode(raw);
        self.execute(insn);
        self.insn_count += 1;
    }

    fn execute(&mut self, insn: Instruction) {
        match insn {
            // ── Data processing immediate ──────────────────────
            Instruction::AddImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::SubImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::AddsImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.set_nzcv_add(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::SubsImm {
                sf,
                rd,
                rn,
                imm,
                shift,
            } => {
                let a = self.read_gpr_or_sp(rn);
                let b = if shift {
                    (imm as u64) << 12
                } else {
                    imm as u64
                };
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.set_nzcv_sub(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::MovZ { sf, rd, imm, hw } => {
                let val = (imm as u64) << (hw as u64 * 16);
                let val = if sf { val } else { Self::trunc32(val) };
                self.write_gpr(rd, val);
                self.pc += 4;
            }
            Instruction::MovK { sf: _, rd, imm, hw } => {
                let shift = hw as u64 * 16;
                let mask = 0xFFFFu64 << shift;
                let old = self.read_gpr(rd);
                let val = (old & !mask) | ((imm as u64) << shift);
                self.write_gpr(rd, val);
                self.pc += 4;
            }
            Instruction::MovN { sf, rd, imm, hw } => {
                let val = !((imm as u64) << (hw as u64 * 16));
                let val = if sf { val } else { Self::trunc32(val) };
                self.write_gpr(rd, val);
                self.pc += 4;
            }
            // ── Logical immediate ──────────────────────────────
            Instruction::AndImm { sf, rd, rn, imm } => {
                let result = self.read_gpr_or_sp(rn) & imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::OrrImm { sf, rd, rn, imm } => {
                let result = self.read_gpr_or_sp(rn) | imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::EorImm { sf, rd, rn, imm } => {
                let result = self.read_gpr_or_sp(rn) ^ imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr_or_sp(rd, result);
                self.pc += 4;
            }
            Instruction::AndsImm { sf, rd, rn, imm } => {
                let result = self.read_gpr(rn) & imm;
                let result = if sf { result } else { Self::trunc32(result) };
                self.set_nzcv_logic(result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Data processing register ───────────────────────
            Instruction::AddReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::SubReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AddsReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_add(b)
                } else {
                    Self::trunc32(a.wrapping_add(b))
                };
                self.set_nzcv_add(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::SubsReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let a = self.read_gpr(rn);
                let b = Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf {
                    a.wrapping_sub(b)
                } else {
                    Self::trunc32(a.wrapping_sub(b))
                };
                self.set_nzcv_sub(a, b, result, sf);
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::AndReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) & Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::OrrReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) | Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::EorReg {
                sf,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let width = if sf { 64 } else { 32 };
                let result =
                    self.read_gpr(rn) ^ Self::apply_shift(self.read_gpr(rm), shift, amount, width);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Multiply/Divide ────────────────────────────────
            Instruction::Madd { sf, rd, rn, rm, ra } => {
                let a = self.read_gpr(rn);
                let b = self.read_gpr(rm);
                let c = self.read_gpr(ra);
                let result = c.wrapping_add(a.wrapping_mul(b));
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Msub { sf, rd, rn, rm, ra } => {
                let a = self.read_gpr(rn);
                let b = self.read_gpr(rm);
                let c = self.read_gpr(ra);
                let result = c.wrapping_sub(a.wrapping_mul(b));
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Sdiv { sf, rd, rn, rm } => {
                let (a, b) = if sf {
                    (self.read_gpr(rn) as i64, self.read_gpr(rm) as i64)
                } else {
                    (
                        self.read_gpr(rn) as i32 as i64,
                        self.read_gpr(rm) as i32 as i64,
                    )
                };
                let result = if b == 0 {
                    0
                } else if a == i64::MIN && b == -1 {
                    a
                } else {
                    a.wrapping_div(b)
                };
                let result = if sf {
                    result as u64
                } else {
                    Self::trunc32(result as u64)
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Udiv { sf, rd, rn, rm } => {
                let (a, b) = if sf {
                    (self.read_gpr(rn), self.read_gpr(rm))
                } else {
                    (
                        self.read_gpr(rn) & 0xFFFF_FFFF,
                        self.read_gpr(rm) & 0xFFFF_FFFF,
                    )
                };
                let result = a.checked_div(b).unwrap_or(0);
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Shifts ─────────────────────────────────────────
            Instruction::Lslv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) % width;
                let result = self.read_gpr(rn) << shift;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Lsrv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) % width;
                let val = if sf {
                    self.read_gpr(rn)
                } else {
                    self.read_gpr(rn) & 0xFFFF_FFFF
                };
                let result = val >> shift;
                let result = if sf { result } else { Self::trunc32(result) };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            Instruction::Asrv { sf, rd, rn, rm } => {
                let width = if sf { 64u32 } else { 32 };
                let shift = (self.read_gpr(rm) as u32) % width;
                let result = if sf {
                    ((self.read_gpr(rn) as i64) >> shift) as u64
                } else {
                    Self::trunc32(((self.read_gpr(rn) as i32) >> shift) as u64)
                };
                self.write_gpr(rd, result);
                self.pc += 4;
            }
            // ── Loads and stores ───────────────────────────────
            Instruction::LdrImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8 } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let val = self.mem_read(
                    addr.wrapping_add(if wb == WriteBack::None {
                        offset as u64
                    } else {
                        0
                    }),
                    size,
                );
                let val = if !sf { val & 0xFFFF_FFFF } else { val };
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::StrImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8 } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let val = self.read_gpr(rt);
                self.mem_write(
                    addr.wrapping_add(if wb == WriteBack::None {
                        offset as u64
                    } else {
                        0
                    }),
                    size,
                    val,
                );
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrbImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let val = self.mem_read(eff, 1) & 0xFF;
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::StrbImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                self.mem_write(eff, 1, self.read_gpr(rt) & 0xFF);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrhImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let val = self.mem_read(eff, 2) & 0xFFFF;
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::StrhImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                self.mem_write(eff, 2, self.read_gpr(rt) & 0xFFFF);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrswImm { rt, rn, offset, wb } => {
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let val = self.mem_read(eff, 4) as i32 as i64 as u64;
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrLit { sf, rt, offset } => {
                let addr = self.pc.wrapping_add(offset as u64);
                let size = if sf { 8 } else { 4 };
                let val = self.mem_read(addr, size);
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Ldp {
                sf,
                rt,
                rt2,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8usize } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let v1 = self.mem_read(eff, size);
                let v2 = self.mem_read(eff + size as u64, size);
                self.write_gpr(rt, if sf { v1 } else { v1 & 0xFFFF_FFFF });
                self.write_gpr(rt2, if sf { v2 } else { v2 & 0xFFFF_FFFF });
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::Stp {
                sf,
                rt,
                rt2,
                rn,
                offset,
                wb,
            } => {
                let size = if sf { 8usize } else { 4 };
                let base = self.read_gpr_or_sp(rn);
                let addr = match wb {
                    WriteBack::Pre => base.wrapping_add(offset as u64),
                    _ => base,
                };
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                self.mem_write(eff, size, self.read_gpr(rt));
                self.mem_write(eff + size as u64, size, self.read_gpr(rt2));
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            // ── Branches ───────────────────────────────────────
            Instruction::B { offset } => {
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Bl { offset } => {
                self.regs[30] = self.pc + 4; // X30 = LR
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Br { rn } => {
                self.pc = self.read_gpr(rn);
            }
            Instruction::Blr { rn } => {
                let target = self.read_gpr(rn);
                self.regs[30] = self.pc + 4;
                self.pc = target;
            }
            Instruction::Ret { rn } => {
                self.pc = self.read_gpr(rn);
            }
            Instruction::BCond { cond, offset } => {
                if self.cond_holds(cond) {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            Instruction::Cbz { sf, rt, offset } => {
                let val = if sf {
                    self.read_gpr(rt)
                } else {
                    self.read_gpr(rt) & 0xFFFF_FFFF
                };
                if val == 0 {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            Instruction::Cbnz { sf, rt, offset } => {
                let val = if sf {
                    self.read_gpr(rt)
                } else {
                    self.read_gpr(rt) & 0xFFFF_FFFF
                };
                if val != 0 {
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += 4;
                }
            }
            // ── Address generation ─────────────────────────────
            Instruction::Adr { rd, offset } => {
                self.write_gpr(rd, self.pc.wrapping_add(offset as u64));
                self.pc += 4;
            }
            Instruction::Adrp { rd, offset } => {
                let base = self.pc & !0xFFF;
                self.write_gpr(rd, base.wrapping_add(offset as u64));
                self.pc += 4;
            }
            // ── System ─────────────────────────────────────────
            Instruction::Svc { .. } => {
                self.halted = true;
            }
            Instruction::Mrs { rt, sysreg } => {
                let val = match sysreg {
                    SYSREG_NZCV => self.nzcv as u64,
                    SYSREG_DAIF => self.daif as u64,
                    SYSREG_VBAR_EL1 => self.vbar_el1,
                    SYSREG_ELR_EL1 => self.elr_el1,
                    SYSREG_SPSR_EL1 => self.spsr_el1,
                    SYSREG_ICC_IAR1 | SYSREG_ICC_PMR | SYSREG_ICC_BPR1 | SYSREG_ICC_IGRPEN1 => {
                        if let Some(ref gic) = self.gic {
                            gic.read_icc_reg(self.cpu_id, sysreg)
                        } else {
                            0
                        }
                    }
                    _ => 0,
                };
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Msr { rt, sysreg } => {
                let val = self.read_gpr(rt);
                match sysreg {
                    SYSREG_NZCV => self.nzcv = (val as u32) & 0xF000_0000,
                    SYSREG_DAIF => self.daif = (val as u32) & 0x3C0,
                    SYSREG_VBAR_EL1 => self.vbar_el1 = val,
                    SYSREG_ELR_EL1 => self.elr_el1 = val,
                    SYSREG_SPSR_EL1 => self.spsr_el1 = val,
                    SYSREG_ICC_PMR | SYSREG_ICC_EOIR1 | SYSREG_ICC_BPR1 | SYSREG_ICC_IGRPEN1 => {
                        if let Some(ref gic) = self.gic {
                            gic.write_icc_reg(self.cpu_id, sysreg, val);
                        }
                    }
                    _ => {}
                }
                self.pc += 4;
            }
            Instruction::Eret => {
                self.pc = self.elr_el1;
                self.nzcv = (self.spsr_el1 as u32) & 0xF000_0000;
                self.daif = (self.spsr_el1 as u32) & 0x3C0;
            }
            Instruction::Nop => {
                self.pc += 4;
            }
            Instruction::Wfi => {
                self.pc += 4;
            }
            Instruction::Unknown(_) => {
                self.halted = true;
            }
        }
    }
    fn jit_load(cpu_ptr: *mut u8, addr: u64, size: usize, _fault: *mut u64) -> u64 {
        // SAFETY: generated code passes the live `cpu_ptr` from the shared
        // `HelperContext`; `jit_step` moves the engine out of the CPU so no
        // other reference to the CPU is live across the call.
        let cpu = unsafe { &*(cpu_ptr as *const ArmCpu) };
        cpu.mem_read(addr, size)
    }

    fn jit_store(cpu_ptr: *mut u8, addr: u64, size: usize, value: u64, _fault: *mut u64) -> u64 {
        // SAFETY: same pointer/lifetime contract as `jit_load`.
        let cpu = unsafe { &mut *(cpu_ptr as *mut ArmCpu) };
        cpu.mem_write(addr, size, value);
        0
    }

    fn jit_step(&mut self) -> bool {
        // Move the engine out of the CPU so generated-code helpers can
        // reconstruct `&mut ArmCpu` without aliasing `&mut ArmJitEngine`.
        let mut jit = match self.jit.take() {
            Some(jit) => jit,
            None => return false,
        };
        let mut state = ArmJitState {
            regs: self.regs,
            sp: self.sp,
            pc: self.pc,
            nzcv: self.nzcv as u64,
            daif: self.daif as u64,
            vbar_el1: self.vbar_el1,
            elr_el1: self.elr_el1,
            spsr_el1: self.spsr_el1,
            exit_reason: 0,
            exit_pc: 0,
            insn_count: 0,
        };
        // SAFETY: `self` outlives `jit.execute`; the engine is a local and no
        // `&mut ArmCpu` is live while this pointer is formed. Generated-code
        // helpers dereference it sequentially.
        let self_ptr = self as *mut ArmCpu as *mut u8;
        let mut context = ArmHelperContext::new(self_ptr, Self::jit_load, Self::jit_store);
        let fetch = |pc: u64| -> Result<u64, (u64, u64)> {
            // SAFETY: called synchronously while compiling a block; the
            // engine is a local variable and no CPU reference aliases it.
            let cpu = unsafe { &*(self_ptr as *const ArmCpu) };
            Ok(cpu.mem_read(pc, 4))
        };
        let ok = jit.execute(&mut state, &mut context, &fetch);
        self.jit = Some(jit);
        if !ok {
            return false;
        }
        self.regs = state.regs;
        self.sp = state.sp;
        self.nzcv = state.nzcv as u32;
        self.daif = state.daif as u32;
        self.vbar_el1 = state.vbar_el1;
        self.elr_el1 = state.elr_el1;
        self.spsr_el1 = state.spsr_el1;
        self.pc = state.pc;
        self.insn_count += state.insn_count;
        if state.exit_reason == EXIT_SVC {
            self.halted = true;
        }
        true
    }
}

impl Unit for ArmCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "rhetsim-cpu-arm"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.regs = [0; 31];
        self.sp = 0;
        self.pc = self.mem_base;
        self.nzcv = 0;
        self.daif = 0;
        self.vbar_el1 = 0;
        self.elr_el1 = 0;
        self.spsr_el1 = 0;
        self.halted = false;
        self.insn_count = 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }
}

impl ExecutionBackend for ArmCpu {
    fn exec(&mut self, budget_ns: u64) -> OmniResult<u64> {
        let mut executed = 0u64;
        while executed < budget_ns && !self.halted {
            if self.check_interrupt() {
                executed += 1;
                continue;
            }
            let before = self.insn_count;
            let used_jit = self.jit_step();
            if !used_jit {
                self.step();
            }
            let ran = self.insn_count - before;
            executed += ran.max(1);
        }
        Ok(executed)
    }

    fn reset(&mut self) -> OmniResult<()> {
        Unit::reset(self)
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn resume(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn save_state(&self) -> OmniResult<Vec<u8>> {
        let mut state = Vec::with_capacity(31 * 8 + 8 + 8 + 4 + 1);
        for r in &self.regs {
            state.extend_from_slice(&r.to_le_bytes());
        }
        state.extend_from_slice(&self.sp.to_le_bytes());
        state.extend_from_slice(&self.pc.to_le_bytes());
        state.extend_from_slice(&self.nzcv.to_le_bytes());
        state.push(self.halted as u8);
        Ok(state)
    }

    fn load_state(&mut self, data: &[u8]) -> OmniResult<()> {
        let min = 31 * 8 + 8 + 8 + 4 + 1;
        if data.len() < min {
            return Err(OmniError::SnapshotError("aarch64 state too short".into()));
        }
        for (i, reg) in self.regs.iter_mut().take(31).enumerate() {
            let off = i * 8;
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[off..off + 8]);
            *reg = u64::from_le_bytes(buf);
        }
        let mut buf8 = [0u8; 8];
        buf8.copy_from_slice(&data[248..256]);
        self.sp = u64::from_le_bytes(buf8);
        buf8.copy_from_slice(&data[256..264]);
        self.pc = u64::from_le_bytes(buf8);
        let mut buf4 = [0u8; 4];
        buf4.copy_from_slice(&data[264..268]);
        self.nzcv = u32::from_le_bytes(buf4);
        self.halted = data[268] != 0;
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "aarch64-interp"
    }
}
