//! Main instruction dispatch and M/A extension helpers.

use super::*;

impl RiscvCpu {
    pub(super) fn execute_vector(&mut self, raw: u32) {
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
                self.vector_load_store(raw, funct3, vd, rs1, false);
            }
            0x27 => {
                self.vector_load_store(raw, funct3, vd, rs1, true);
            }
            0x57 => match funct3 {
                7 => {
                    self.vector_set_vl(raw);
                }
                _ => {
                    self.vector_alu(raw, funct3, vd, vs2, rs1);
                }
            },
            _ => self.illegal_insn(),
        }
    }
    pub(super) fn execute(&mut self, insn: Instruction) {
        match insn {
            Instruction::Lui { rd, imm } => {
                self.set_rd(rd, imm as u64);
                self.pc += self.insn_size;
            }
            Instruction::Auipc { rd, imm } => {
                self.set_rd(rd, self.pc.wrapping_add(imm as u64));
                self.pc += self.insn_size;
            }
            Instruction::Jal { rd, offset } => {
                self.set_rd(rd, self.pc + self.insn_size);
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Jalr { rd, rs1, offset } => {
                let target = (self.regs[rs1 as usize].wrapping_add(offset as u64)) & !1;
                self.set_rd(rd, self.pc + self.insn_size);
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
                    self.pc = self.pc.wrapping_add(offset as u64);
                } else {
                    self.pc += self.insn_size;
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
                let pa = match self.translate(va, mmu::AccessType::Load, size) {
                    Ok(pa) => pa,
                    Err(fault) => {
                        self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                };
                let val = match funct3 {
                    0 => self.phys_read(pa, 1) as i8 as i64 as u64,
                    1 => self.phys_read(pa, 2) as i16 as i64 as u64,
                    2 => self.phys_read(pa, 4) as i32 as i64 as u64,
                    3 => self.phys_read(pa, 8),
                    4 => self.phys_read(pa, 1),
                    5 => self.phys_read(pa, 2),
                    6 => self.phys_read(pa, 4),
                    _ => 0,
                };
                self.set_rd(rd, val);
                self.pc += self.insn_size;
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
                let pa = match self.translate(va, mmu::AccessType::Store, size) {
                    Ok(pa) => pa,
                    Err(fault) => {
                        self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                };
                let val = self.regs[rs2 as usize];
                match funct3 {
                    0 => self.phys_write(pa, 1, val),
                    1 => self.phys_write(pa, 2, val),
                    2 => self.phys_write(pa, 4, val),
                    3 => self.phys_write(pa, 8, val),
                    _ => {}
                }
                self.pc += self.insn_size;
            }
            Instruction::FpLoad {
                width,
                rd,
                rs1,
                offset,
            } => {
                if self.require_fp() {
                    self.execute_fp_load(width, rd, rs1, offset);
                }
            }
            Instruction::FpStore {
                width,
                rs1,
                rs2,
                offset,
            } => {
                if self.require_fp() {
                    self.execute_fp_store(width, rs1, rs2, offset);
                }
            }
            Instruction::FpOp {
                funct7,
                funct3,
                rd,
                rs1,
                rs2,
            } => {
                if self.require_fp() {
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
                if self.require_fp() {
                    self.execute_fp_fma(opcode, funct7, rm, rd, rs1, rs2, rs3);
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
            Instruction::Cbo { op, rs1 } => self.execute_cbo(op, rs1),
            Instruction::TheadSync => {
                self.pc += self.insn_size;
            }
            Instruction::Thead { raw } => self.execute_thead(raw),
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
                self.pc += self.insn_size;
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
                self.pc += self.insn_size;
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
                self.pc += self.insn_size;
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
                self.pc += self.insn_size;
            }
            Instruction::Csr {
                funct3,
                rd,
                rs1,
                csr,
            } => {
                let csr_priv = ((csr >> 8) & 0x3) as u8;
                if csr_priv > self.priv_mode {
                    self.illegal_insn();
                    return;
                }
                // Vector CSRs are inaccessible without an implemented V
                // extension, or while mstatus.VS is Off; the RT-Smart handler
                // enables VS and retries the access.
                if csr::is_vector_csr(csr)
                    && (!self.csr.vector_present() || self.csr.mstatus & csr::MSTATUS_VS_MASK == 0)
                {
                    self.illegal_insn();
                    return;
                }
                if matches!(csr, csr::FFLAGS | csr::FRM | csr::FCSR) && !self.require_fp() {
                    return;
                }
                if csr == csr::SATP
                    && self.priv_mode == csr::PRV_S
                    && self.csr.mstatus & csr::MSTATUS_TVM != 0
                {
                    self.illegal_insn();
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
                    self.illegal_insn();
                    return;
                }
                let old = match self.csr.read(csr, self.time()) {
                    Some(v) => v,
                    None => {
                        // Unsupported CSR: illegal instruction.
                        self.illegal_insn();
                        return;
                    }
                };
                let old_mstatus = self.csr.mstatus;
                let src = self.regs[rs1 as usize];
                match funct3 {
                    1 => {
                        self.set_rd(rd, old);
                        self.csr.write(csr, src);
                    }
                    2 => {
                        self.set_rd(rd, old);
                        if rs1 != 0 {
                            self.csr.write(csr, old | src);
                        }
                    }
                    3 => {
                        self.set_rd(rd, old);
                        if rs1 != 0 {
                            self.csr.write(csr, old & !src);
                        }
                    }
                    5 => {
                        self.set_rd(rd, old);
                        self.csr.write(csr, rs1 as u64);
                    }
                    6 => {
                        self.set_rd(rd, old);
                        if rs1 != 0 {
                            self.csr.write(csr, old | rs1 as u64);
                        }
                    }
                    7 => {
                        self.set_rd(rd, old);
                        if rs1 != 0 {
                            self.csr.write(csr, old & !(rs1 as u64));
                        }
                    }
                    _ => {}
                }
                let wrote = match funct3 {
                    1 | 5 => true,
                    2 | 3 | 6 | 7 => rs1 != 0,
                    _ => false,
                };
                if wrote && csr == csr::MINSTRET {
                    self.suppress_instret = true;
                }
                match csr {
                    csr::SATP => {
                        self.satp_writes += 1;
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
                        if let Some(jit) = self.jit.as_mut() {
                            jit.invalidate_all();
                        }
                    }
                    _ => {}
                }
                self.pc += self.insn_size;
                // Enabling interrupts must be visible at the next instruction
                // boundary. The exec loop polls every 1024 instructions, but
                // the Linux idle loop is much shorter: `csrsi sstatus,2`
                // directly followed by its next WFI would otherwise never see
                // a pending timer interrupt.
                if wrote
                    && matches!(
                        csr,
                        csr::MSTATUS | csr::SSTATUS | csr::MIE | csr::SIE | csr::MIP | csr::SIP
                    )
                {
                    self.check_interrupt();
                }
            }
            Instruction::Mret => {
                if self.priv_mode != csr::PRV_M {
                    self.illegal_insn();
                    return;
                }
                let (pc, mode) = self.csr.mret();
                self.trace_trap_return("mret", pc, mode);
                self.pc = pc;
                self.enter_priv(mode);
            }
            Instruction::Sret => {
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TSR != 0)
                {
                    self.illegal_insn();
                    return;
                }
                let (pc, mode) = self.csr.sret();
                self.trace_trap_return("sret", pc, mode);
                self.pc = pc;
                self.enter_priv(mode);
            }
            Instruction::Wfi => {
                if self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TW != 0 {
                    self.illegal_insn();
                    return;
                }
                self.wfi = true;
                self.wfi_pulse = true;
                self.pc += self.insn_size;
            }
            Instruction::SfenceVma { .. } => {
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TVM != 0)
                {
                    self.illegal_insn();
                    return;
                }
                self.tlb.flush();
                self.flush_fast_tlb();
                self.pc += self.insn_size;
            }
            Instruction::Amo {
                funct5,
                aq: _,
                rl: _,
                funct3,
                rd,
                rs1,
                rs2,
            } => {
                let va = self.regs[rs1 as usize];
                let access = if funct5 == 0x02 {
                    mmu::AccessType::Load
                } else {
                    mmu::AccessType::Store
                };
                let size = if funct3 == 2 { 4 } else { 8 };
                let pa = match self.translate(va, access, size) {
                    Ok(pa) => pa,
                    Err(fault) => {
                        self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                };
                self.exec_amo(funct5, funct3, rd, rs2, pa);
                self.pc += self.insn_size;
            }
            Instruction::Ecall => {
                let cause = match self.priv_mode {
                    0 => 8,
                    1 => 9,
                    3 => 11,
                    _ => 8,
                };
                self.take_trap(cause, 0);
            }
            Instruction::Ebreak => {
                self.take_trap(3, self.pc);
            }
            Instruction::Fence => {
                if self.mttcg.is_some() {
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
                self.pc += self.insn_size;
            }
            Instruction::FenceI => {
                // A cold interpreted FENCE.I must flush this hart's JIT cache
                // too (the compiled exit does); MTTCG additionally bumps the
                // shared epoch so remote harts drop stale blocks.
                self.fence_i();
                self.pc += self.insn_size;
            }
            Instruction::Vector { raw } => {
                self.execute_vector(raw);
            }
            Instruction::Unknown(_) => {
                self.illegal_insn();
            }
        }
    }
    pub(super) fn exec_m(&self, funct3: u8, a: u64, b: u64) -> u64 {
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
    pub(super) fn exec_m32(&self, funct3: u8, a: u32, b: u32) -> u32 {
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
    pub(super) fn exec_amo(&mut self, funct5: u8, funct3: u8, rd: u8, rs2: u8, pa: u64) {
        let src2 = self.regs[rs2 as usize];
        let is_word = funct3 == 2;

        if let Some(monitor) = self.mttcg.as_ref().map(|ctx| Arc::clone(&ctx.monitor)) {
            let size = if is_word {
                MemAccessSize::U32
            } else {
                MemAccessSize::U64
            };
            let hart = self.csr.mhartid;
            match funct5 {
                0x02 => {
                    // LR: load and register a reservation.
                    let raw = self.phys_atomic_load(pa, size);
                    let val = if is_word {
                        raw as i32 as i64 as u64
                    } else {
                        raw
                    };
                    monitor.lock().reserve(hart, pa, size as u8, raw);
                    self.set_rd(rd, val);
                }
                0x03 => {
                    // SC: succeed only if the reservation is still valid and
                    // the compare-exchange matches the value loaded by LR.
                    let mut state = monitor.lock();
                    let success = match state.check_reservation(hart, pa, size as u8) {
                        Some(expected) => {
                            let old = self.phys_atomic_cas(pa, size, expected, src2);
                            if old == expected {
                                state.sc_done();
                                true
                            } else {
                                false
                            }
                        }
                        None => false,
                    };
                    state.clear(hart);
                    drop(state);
                    self.set_rd(rd, if success { 0 } else { 1 });
                }
                _ => {
                    let op = amo_op(funct5);
                    let mut state = monitor.lock();
                    let raw_old = self.phys_atomic_rmw(pa, size, op, src2);
                    state.amo_done();
                    drop(state);
                    let old = if is_word {
                        raw_old as i32 as i64 as u64
                    } else {
                        raw_old
                    };
                    self.set_rd(rd, old);
                }
            }
            self.reservation = None;
            return;
        }

        match funct5 {
            0x02 => {
                // LR
                let val = if is_word {
                    self.phys_read(pa, 4) as i32 as i64 as u64
                } else {
                    self.phys_read(pa, 8)
                };
                self.set_rd(rd, val);
                self.reservation = Some(pa);
            }
            0x03 => {
                // SC
                if self.reservation == Some(pa) {
                    if is_word {
                        self.phys_write(pa, 4, src2);
                    } else {
                        self.phys_write(pa, 8, src2);
                    }
                    self.set_rd(rd, 0);
                } else {
                    self.set_rd(rd, 1);
                }
                self.reservation = None;
            }
            _ => {
                let (old, new_val) = if is_word {
                    let old = self.phys_read(pa, 4) as i32 as i64 as u64;
                    let s2 = src2 as i32;
                    let o = old as i32;
                    let nv = match funct5 {
                        0x01 => src2 as u32,
                        0x00 => o.wrapping_add(s2) as u32,
                        0x04 => (old as u32) ^ (src2 as u32),
                        0x0C => (old as u32) & (src2 as u32),
                        0x08 => (old as u32) | (src2 as u32),
                        0x10 => o.min(s2) as u32,
                        0x14 => o.max(s2) as u32,
                        0x18 => (old as u32).min(src2 as u32),
                        0x1C => (old as u32).max(src2 as u32),
                        _ => old as u32,
                    };
                    (old, nv as i32 as i64 as u64)
                } else {
                    let old = self.phys_read(pa, 8);
                    let nv = match funct5 {
                        0x01 => src2,
                        0x00 => (old as i64).wrapping_add(src2 as i64) as u64,
                        0x04 => old ^ src2,
                        0x0C => old & src2,
                        0x08 => old | src2,
                        0x10 => (old as i64).min(src2 as i64) as u64,
                        0x14 => (old as i64).max(src2 as i64) as u64,
                        0x18 => old.min(src2),
                        0x1C => old.max(src2),
                        _ => old,
                    };
                    (old, nv)
                };
                if is_word {
                    self.phys_write(pa, 4, new_val);
                } else {
                    self.phys_write(pa, 8, new_val);
                }
                self.set_rd(rd, old);
            }
        }
    }
    pub(super) fn execute_cbo(&mut self, op: u8, rs1: u8) {
        match op {
            0..=2 => {}
            4 => {
                let base = self.regs[rs1 as usize] & !0x3F;
                for offset in (0..64).step_by(8) {
                    let va = base + offset;
                    let pa = match self.translate(va, mmu::AccessType::Store, 8) {
                        Ok(pa) => pa,
                        Err(fault) => {
                            self.take_trap(fault.cause, fault.tval);
                            return;
                        }
                    };
                    self.phys_write(pa, 8, 0);
                }
            }
            _ => {
                self.illegal_insn();
                return;
            }
        }
        self.pc += self.insn_size;
    }
}
