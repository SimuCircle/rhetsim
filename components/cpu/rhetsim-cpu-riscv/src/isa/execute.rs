//! Main instruction dispatch and M/A extension helpers.

use super::*;
use crate::isa::profile::IsaExtensions;

impl ArchState {
    pub(crate) fn execute_vector(&mut self, mem: &mut dyn MemoryOps, raw: u32) {
        if !self.require_vector() {
            return;
        }
        rvv_census::record_hit(raw, self.pc);
        let opcode = raw & 0x7F;
        let funct3 = ((raw >> 12) & 7) as u8;
        let vd = ((raw >> 7) & 0x1F) as u8;
        let rs1 = ((raw >> 15) & 0x1F) as u8;
        let vs2 = ((raw >> 20) & 0x1F) as u8;
        match opcode {
            0x07 => {
                self.vector_load_store(mem, raw, funct3, vd, rs1, false);
            }
            0x27 => {
                self.vector_load_store(mem, raw, funct3, vd, rs1, true);
            }
            0x57 => match funct3 {
                7 => {
                    self.vector_set_vl(raw);
                }
                _ => {
                    self.vector_alu(raw, funct3, vd, vs2, rs1);
                }
            },
            _ => {
                let _ = self.illegal_insn();
            }
        }
    }
    pub fn execute(&mut self, mem: &mut dyn MemoryOps, insn: Instruction) {
        match insn {
            Instruction::Lui { rd, imm } => {
                self.set_rd(rd, imm as u64);
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Auipc { rd, imm } => {
                self.set_rd(rd, self.pc.wrapping_add(imm as u64));
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Jal { rd, offset } => {
                let target = self.pc.wrapping_add(offset as u64);
                if !self.csr.has_compressed() && target & 0x2 != 0 {
                    let _ = self.take_trap(0, target);
                    return;
                }
                self.set_rd(rd, self.pc.wrapping_add(self.insn_size));
                self.pc = target;
            }
            Instruction::Jalr { rd, rs1, offset } => {
                let target = (self.regs[rs1 as usize].wrapping_add(offset as u64)) & !1;
                if !self.csr.has_compressed() && target & 0x2 != 0 {
                    let _ = self.take_trap(0, target);
                    return;
                }
                self.set_rd(rd, self.pc.wrapping_add(self.insn_size));
                self.pc = target;
            }
            Instruction::Branch {
                funct3,
                rs1,
                rs2,
                offset,
            } => {
                let a = self.regs[rs1 as usize];
                let b = self.regs[rs2 as usize];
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
                    let target = self.pc.wrapping_add(offset as u64);
                    if !self.csr.has_compressed() && target & 0x2 != 0 {
                        let _ = self.take_trap(0, target);
                        return;
                    }
                    self.pc = target;
                } else {
                    self.pc = self.pc.wrapping_add(self.insn_size);
                }
            }
            Instruction::Load {
                funct3,
                rd,
                rs1,
                offset,
            } => {
                let va = self.regs[rs1 as usize].wrapping_add(offset as u64);
                let size = match funct3 {
                    0 | 4 => 1,
                    1 | 5 => 2,
                    2 | 6 => 4,
                    _ => 8,
                };
                let raw = match mem.load(self, va, size as usize) {
                    Ok(val) => val,
                    Err(fault) => {
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                };
                let val = match funct3 {
                    0 => raw as i8 as i64 as u64,
                    1 => raw as i16 as i64 as u64,
                    2 => raw as i32 as i64 as u64,
                    3 => raw,
                    4 => raw & 0xFF,
                    5 => raw & 0xFFFF,
                    6 => raw & 0xFFFF_FFFF,
                    _ => 0,
                };
                self.set_rd(rd, val);
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Store {
                funct3,
                rs1,
                rs2,
                offset,
            } => {
                let va = self.regs[rs1 as usize].wrapping_add(offset as u64);
                let size = match funct3 {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    _ => 8,
                };
                let val = self.regs[rs2 as usize];
                if let Err(fault) = mem.store(self, va, size as usize, val) {
                    let _ = self.take_trap(fault.cause, fault.tval);
                    return;
                }
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::FpLoad {
                width,
                rd,
                rs1,
                offset,
            } => {
                let ok = if width == 8 {
                    self.require_double()
                } else {
                    self.require_fp()
                };
                if ok {
                    self.execute_fp_load(mem, width, rd, rs1, offset);
                }
            }
            Instruction::FpStore {
                width,
                rs1,
                rs2,
                offset,
            } => {
                let ok = if width == 8 {
                    self.require_double()
                } else {
                    self.require_fp()
                };
                if ok {
                    self.execute_fp_store(mem, width, rs1, rs2, offset);
                }
            }
            Instruction::FpOp {
                funct7,
                funct3,
                rd,
                rs1,
                rs2,
            } => {
                let ok = if Self::fp_op_needs_double(funct7) {
                    self.require_double()
                } else {
                    self.require_fp()
                };
                if ok {
                    self.execute_fp_op(funct7, funct3, rd, rs1, rs2);
                }
            }
            Instruction::FpFma {
                opcode,
                funct7,
                rm,
                rd,
                rs1,
                rs2,
                rs3,
            } => {
                // FMA funct7 carries rs3 in bits [6:2], so only bit 0
                // selects binary64 vs binary32 (funct7 == 0x20 is a valid
                // single-precision FMA when rs3 == f8).
                let ok = if funct7 & 1 != 0 {
                    self.require_double()
                } else {
                    self.require_fp()
                };
                if ok {
                    self.execute_fp_fma(super::fp_exec::FpFmaOp {
                        opcode,
                        funct7,
                        rm,
                        rd,
                        rs1,
                        rs2,
                        rs3,
                    });
                }
            }
            Instruction::Bitmanip {
                opcode,
                funct7,
                funct3,
                rd,
                rs1,
                rs2,
            } => self.execute_bitmanip(opcode, funct7, funct3, rd, rs1, rs2),
            Instruction::BitmanipImm {
                opcode,
                funct3,
                rd,
                rs1,
                funct12,
            } => self.execute_bitmanip_imm(opcode, funct3, rd, rs1, funct12),
            Instruction::Cbo { op, rs1 } => self.execute_cbo(mem, op, rs1),
            Instruction::TheadSync => {
                if self.cpu_type.has_xthead_sync() {
                    // th.sync orders memory and devices; model it as a full
                    // host barrier just like FENCE in an SMP build.
                    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                    self.pc = self.pc.wrapping_add(self.insn_size);
                } else {
                    let _ = self.illegal_insn();
                }
            }
            Instruction::Thead { raw } => {
                if self.cpu_type.has_xthead() {
                    self.execute_thead(mem, raw);
                } else {
                    let _ = self.illegal_insn();
                }
            }
            Instruction::OpImm {
                funct3,
                rd,
                rs1,
                imm,
                funct7,
            } => {
                let src = self.regs[rs1 as usize];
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
                self.set_rd(rd, val);
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Op {
                funct3,
                funct7,
                rd,
                rs1,
                rs2,
            } => {
                let a = self.regs[rs1 as usize];
                let b = self.regs[rs2 as usize];
                let val = if funct7 == 0x01 {
                    if !self.csr.has_m() {
                        let _ = self.illegal_insn();
                        return;
                    }
                    self.exec_m(funct3, a, b)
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
                self.set_rd(rd, val);
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::OpImm32 {
                funct3,
                rd,
                rs1,
                imm,
                funct7,
            } => {
                let src = self.regs[rs1 as usize] as u32;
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
                self.set_rd(rd, val as i32 as i64 as u64);
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Op32 {
                funct3,
                funct7,
                rd,
                rs1,
                rs2,
            } => {
                let a = self.regs[rs1 as usize] as u32;
                let b = self.regs[rs2 as usize] as u32;
                let val = if funct7 == 0x01 {
                    if !self.csr.has_m() {
                        let _ = self.illegal_insn();
                        return;
                    }
                    self.exec_m32(funct3, a, b)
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
                self.set_rd(rd, val as i32 as i64 as u64);
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Csr {
                funct3,
                rd,
                rs1,
                csr,
            } => {
                let csr_priv = ((csr >> 8) & 0x3) as u8;
                if csr_priv > self.priv_mode {
                    let _ = self.illegal_insn();
                    return;
                }
                // Vector CSRs are inaccessible without an implemented V
                // extension, or while mstatus.VS is Off; the RT-Smart handler
                // enables VS and retries the access.
                if csr::is_vector_csr(csr)
                    && (!self.cpu_type.has_vector()
                        || !self.csr.vector_present()
                        || self.csr.mstatus & csr::MSTATUS_VS_MASK == 0)
                {
                    let _ = self.illegal_insn();
                    return;
                }
                if !self.csr.counter_access_allowed(csr, self.priv_mode) {
                    let _ = self.illegal_insn();
                    return;
                }
                if matches!(csr, csr::FFLAGS | csr::FRM | csr::FCSR) && !self.require_fp() {
                    return;
                }
                if csr == csr::SATP
                    && self.priv_mode == csr::PRV_S
                    && self.csr.mstatus & csr::MSTATUS_TVM != 0
                {
                    let _ = self.illegal_insn();
                    return;
                }
                // Sstc: S-mode STIMECMP access is illegal unless
                // menvcfg.STCE is set; M-mode access is always allowed.
                if csr == csr::STIMECMP
                    && self.priv_mode == csr::PRV_S
                    && self.csr.menvcfg & csr::MENVCFG_STCE == 0
                {
                    let _ = self.illegal_insn();
                    return;
                }
                let writes = match funct3 {
                    1 | 5 => true,
                    2 | 3 | 6 | 7 => rs1 != 0,
                    _ => false,
                };
                // CSR addresses with bits [11:10] == 11 are read-only; a
                // writing instruction targeting one is illegal.
                if writes && (csr >> 10) & 0x3 == 0x3 {
                    let _ = self.illegal_insn();
                    return;
                }
                let now = mem.time(self);
                let old = match self.csr.read(csr, now) {
                    Some(v) => v,
                    None => {
                        // Unsupported CSR: illegal instruction.
                        let _ = self.illegal_insn();
                        return;
                    }
                };
                let old_mstatus = self.csr.mstatus;
                let src = self.regs[rs1 as usize];
                let write_value = match funct3 {
                    1 => Some(src),
                    2 if rs1 != 0 => Some(old | src),
                    3 if rs1 != 0 => Some(old & !src),
                    5 => Some(rs1 as u64),
                    6 if rs1 != 0 => Some(old | rs1 as u64),
                    7 if rs1 != 0 => Some(old & !(rs1 as u64)),
                    _ => None,
                };
                self.set_rd(rd, old);
                let mut applied = false;
                if let Some(value) = write_value {
                    // With IALIGN=32 a misaligned next fetch cannot be
                    // created by clearing misa.C; WARL ignores the write.
                    let misa_clear_c_blocked = csr == csr::MISA
                        && self.csr.has_compressed()
                        && self.pc & 0x2 != 0
                        && value & (1 << 2) == 0;
                    if !misa_clear_c_blocked {
                        self.csr.write(csr, value);
                        applied = true;
                        if matches!(csr, csr::FFLAGS | csr::FRM | csr::FCSR) && self.csr.has_fp() {
                            self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
                        }
                    }
                }
                if applied && csr == csr::MINSTRET {
                    self.suppress_instret = true;
                }
                if applied {
                    match csr {
                        csr::MISA => {
                            self.tlb.flush();
                            self.flush_fast_tlb();
                            mem.invalidate_code();
                            mem.note_misa_write(self, self.csr.misa);
                        }
                        csr::SATP => {
                            mem.note_satp_write();
                            self.tlb.flush();
                            self.flush_fast_tlb();
                        }
                        csr::MSTATUS | csr::SSTATUS => {
                            // MPRV/MPP change the translation and PMP context and
                            // SUM/MXR change the effective page permissions of
                            // subsequent data accesses.
                            let changed = csr::MSTATUS_MPRV
                                | csr::MSTATUS_MPP_MASK
                                | csr::MSTATUS_SUM
                                | csr::MSTATUS_MXR;
                            if (old_mstatus ^ self.csr.mstatus) & changed != 0 {
                                self.tlb.flush();
                                self.flush_fast_tlb();
                            }
                        }
                        csr::PMPCFG0 | csr::PMPCFG2 | csr::MSECCFG | 0x3B0..=0x3BF => {
                            self.tlb.flush();
                            self.flush_fast_tlb();
                            mem.invalidate_code();
                        }
                        _ => {}
                    }
                }
                self.pc = self.pc.wrapping_add(self.insn_size);
                // Enabling interrupts must be visible at the next instruction
                // boundary. The exec loop polls every 1024 instructions, but
                // the Linux idle loop is much shorter: `csrsi sstatus,2`
                // directly followed by its next WFI would otherwise never see
                // a pending timer interrupt.
                if applied
                    && matches!(
                        csr,
                        csr::MSTATUS | csr::SSTATUS | csr::MIE | csr::SIE | csr::MIP | csr::SIP
                    )
                {
                    self.irq_check_pending = true;
                }
            }
            Instruction::Mret => {
                if self.priv_mode != csr::PRV_M {
                    let _ = self.illegal_insn();
                    return;
                }
                let before_priv = self.effective_priv(mmu::AccessType::Load);
                let (pc, mode) = self.csr.mret();
                self.reservation = None;
                self.trace_trap_return("mret", pc, mode);
                self.pc = pc;
                self.enter_priv(mode);
                self.flush_translation_if_priv_changed(before_priv);
            }
            Instruction::Sret => {
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TSR != 0)
                {
                    let _ = self.illegal_insn();
                    return;
                }
                let before_priv = self.effective_priv(mmu::AccessType::Load);
                let (pc, mode) = self.csr.sret();
                self.reservation = None;
                self.trace_trap_return("sret", pc, mode);
                self.pc = pc;
                self.enter_priv(mode);
                self.flush_translation_if_priv_changed(before_priv);
            }
            Instruction::Wfi => {
                if self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TW != 0 {
                    let _ = self.illegal_insn();
                    return;
                }
                self.wfi = true;
                self.wfi_pulse = true;
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::SfenceVma { rs1, .. } => {
                let va_val = if rs1 == 0 { 0 } else { self.regs[rs1 as usize] };
                let leaf_mask = if va_val != 0 {
                    self.tlb
                        .page_mask_covering(va_val)
                        .or_else(|| mem.sfence_page_mask(self, va_val))
                } else {
                    None
                };
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TVM != 0)
                {
                    let _ = self.illegal_insn();
                    return;
                }
                self.tlb.flush();
                self.flush_fast_tlb();
                if va_val != 0 {
                    if let Some(mask) = leaf_mask {
                        let base = va_val & !mask;
                        let end = base.saturating_add(mask).saturating_add(1);
                        mem.invalidate_code_range(base.saturating_sub(4), end);
                    } else {
                        mem.invalidate_code();
                    }
                } else {
                    mem.invalidate_code();
                }
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Amo {
                funct5,
                aq,
                rl,
                funct3,
                rd,
                rs1,
                rs2,
            } => {
                if !self.csr.has_a()
                    || !self
                        .cpu_type
                        .profile()
                        .implemented
                        .contains(IsaExtensions::A)
                {
                    let _ = self.illegal_insn();
                    return;
                }
                let va = self.regs[rs1 as usize];
                let access = if funct5 == 0x02 {
                    mmu::AccessType::Load
                } else {
                    mmu::AccessType::Store
                };
                let size = if funct3 == 2 { 4 } else { 8 };
                if !va.is_multiple_of(size) {
                    let cause = if funct5 == 0x02 { 4 } else { 6 };
                    let _ = self.take_trap(cause, va);
                    return;
                }
                let pa = match mem.translate(self, va, access, size) {
                    Ok(pa) => pa,
                    Err(fault) => {
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                };
                let src = self.regs[rs2 as usize];
                // aq orders subsequent memory operations after this AMO;
                // rl orders prior operations before it.
                if rl {
                    mem.fence();
                }
                let result = mem.amo_checked(self, funct5, funct3, rd, src, pa);
                if aq {
                    mem.fence();
                }
                if result.is_err() {
                    let cause = if funct5 == 0x02 { 5 } else { 7 };
                    let _ = self.take_trap(cause, va);
                    return;
                }
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Ecall => {
                let cause = match self.priv_mode {
                    0 => 8,
                    1 => 9,
                    3 => 11,
                    _ => 8,
                };
                let _ = self.take_trap(cause, 0);
            }
            Instruction::Ebreak => {
                let pc = self.pc;
                let _ = self.take_trap(3, pc);
            }
            Instruction::Fence => {
                mem.fence();
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::FenceI => {
                // A cold interpreted FENCE.I must flush this hart's JIT cache
                // too (the compiled exit does); MTTCG additionally bumps the
                // shared epoch so remote harts drop stale blocks.
                mem.fence_i();
                self.pc = self.pc.wrapping_add(self.insn_size);
            }
            Instruction::Vector { raw } => {
                self.execute_vector(mem, raw);
            }
            Instruction::Unknown(_) => {
                let _ = self.illegal_insn();
            }
        }
    }
    pub(crate) fn exec_m(&self, funct3: u8, a: u64, b: u64) -> u64 {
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
                let sa = a as i64;
                let sb = b as i64;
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
                let sa = a as i64;
                let sb = b as i64;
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
    }
    pub(crate) fn exec_m32(&self, funct3: u8, a: u32, b: u32) -> u32 {
        match funct3 {
            0 => a.wrapping_mul(b),
            4 => {
                let sa = a as i32;
                let sb = b as i32;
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
                let sa = a as i32;
                let sb = b as i32;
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
    }
    pub(crate) fn execute_cbo(&mut self, mem: &mut dyn MemoryOps, op: u8, rs1: u8) {
        let supported = match op {
            0..=2 => self.cpu_type.has_zicbom(),
            4 => self.cpu_type.has_zicboz(),
            _ => false,
        };
        if !supported {
            let _ = self.illegal_insn();
            return;
        }
        match op {
            0..=2 => {}
            4 => {
                let base = self.regs[rs1 as usize] & !0x3F;
                for offset in (0..64).step_by(8) {
                    let va = base + offset;
                    if let Err(fault) = mem.store(self, va, 8, 0) {
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                }
            }
            _ => {
                let _ = self.illegal_insn();
                return;
            }
        }
        self.pc = self.pc.wrapping_add(self.insn_size);
    }
}
