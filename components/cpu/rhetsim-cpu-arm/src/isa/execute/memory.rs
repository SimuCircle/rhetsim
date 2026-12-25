//! Load/store, exclusive, LSE atomic, and cache-maintenance execution.

use super::*;

impl ArchState {
    pub(super) fn execute_memory(&mut self, mem: &mut dyn MemoryOps, insn: Instruction) -> bool {
        match insn {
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
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                let Some(val) = self.try_load(mem, eff, size) else {
                    return true;
                };
                let val = if !sf { Self::trunc32(val) } else { val };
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
                let eff = addr.wrapping_add(if wb == WriteBack::None {
                    offset as u64
                } else {
                    0
                });
                if !self.try_store(mem, eff, size, self.read_gpr(rt)) {
                    return true;
                }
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
                let Some(val) = self.try_load(mem, eff, 1) else {
                    return true;
                };
                self.write_gpr(rt, val & 0xFF);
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
                if !self.try_store(mem, eff, 1, self.read_gpr(rt) & 0xFF) {
                    return true;
                }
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
                let Some(val) = self.try_load(mem, eff, 2) else {
                    return true;
                };
                self.write_gpr(rt, val & 0xFFFF);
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
                if !self.try_store(mem, eff, 2, self.read_gpr(rt) & 0xFFFF) {
                    return true;
                }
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
                let Some(raw) = self.try_load(mem, eff, 4) else {
                    return true;
                };
                let val = raw as i32 as i64 as u64;
                self.write_gpr(rt, val);
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            Instruction::LdrsbImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let base = self.read_gpr_or_sp(rn);
                let (eff, new_base) = match wb {
                    WriteBack::Pre => {
                        let addr = base.wrapping_add(offset as u64);
                        (addr, Some(addr))
                    }
                    WriteBack::Post => (base, Some(base.wrapping_add(offset as u64))),
                    WriteBack::None => (base.wrapping_add(offset as u64), None),
                };
                let Some(raw) = self.try_load(mem, eff, 1) else {
                    return true;
                };
                self.write_gpr(rt, Self::signed_load_value(raw, 1, sf));
                if let Some(addr) = new_base {
                    self.write_gpr_or_sp(rn, addr);
                }
                self.pc += 4;
            }
            Instruction::LdrshImm {
                sf,
                rt,
                rn,
                offset,
                wb,
            } => {
                let base = self.read_gpr_or_sp(rn);
                let (eff, new_base) = match wb {
                    WriteBack::Pre => {
                        let addr = base.wrapping_add(offset as u64);
                        (addr, Some(addr))
                    }
                    WriteBack::Post => (base, Some(base.wrapping_add(offset as u64))),
                    WriteBack::None => (base.wrapping_add(offset as u64), None),
                };
                let Some(raw) = self.try_load(mem, eff, 2) else {
                    return true;
                };
                self.write_gpr(rt, Self::signed_load_value(raw, 2, sf));
                if let Some(addr) = new_base {
                    self.write_gpr_or_sp(rn, addr);
                }
                self.pc += 4;
            }
            Instruction::LoadStoreReg {
                kind,
                rt,
                rn,
                rm,
                extend,
                shift,
            } => {
                let base = self.read_gpr_or_sp(rn);
                let offset = Self::extend_register(self.read_gpr(rm), extend) << shift;
                let addr = base.wrapping_add(offset);
                if !self.exec_load_store_reg(mem, kind, rt, addr) {
                    return true;
                }
                self.pc += 4;
            }
            Instruction::LdrLit { sf, rt, offset } => {
                let addr = self.pc.wrapping_add(offset as u64);
                let size = if sf { 8 } else { 4 };
                let Some(val) = self.try_load(mem, addr, size) else {
                    return true;
                };
                let val = if sf { val } else { Self::trunc32(val) };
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
                let size = if sf { 8 } else { 4 };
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
                let Some(v1) = self.try_load(mem, eff, size) else {
                    return true;
                };
                let Some(v2) = self.try_load(mem, eff + size as u64, size) else {
                    return true;
                };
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
                let size = if sf { 8 } else { 4 };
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
                if !self.try_store(mem, eff, size, self.read_gpr(rt)) {
                    return true;
                }
                if !self.try_store(mem, eff + size as u64, size, self.read_gpr(rt2)) {
                    return true;
                }
                match wb {
                    WriteBack::Pre => self.write_gpr_or_sp(rn, addr),
                    WriteBack::Post => self.write_gpr_or_sp(rn, base.wrapping_add(offset as u64)),
                    WriteBack::None => {}
                }
                self.pc += 4;
            }
            // ── Load/store exclusive ───────────────────────────
            Instruction::Ldxr {
                size,
                rt,
                rn,
                acquire,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                match mem.exclusive_load(self, addr, size as usize, acquire) {
                    Ok(mut val) => {
                        if size < 8 {
                            val &= (1u64 << (size * 8)) - 1;
                        }
                        self.write_gpr(rt, val);
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Stxr {
                size,
                rs,
                rt,
                rn,
                release,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let value = self.read_gpr(rt);
                match mem.exclusive_store(self, addr, size as usize, value, release) {
                    Ok(success) => {
                        self.write_gpr(rs, u64::from(!success));
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Ldar { size, rt, rn } => {
                let addr = self.read_gpr_or_sp(rn);
                let Some(mut val) = self.try_load(mem, addr, size as usize) else {
                    return true;
                };
                if size < 8 {
                    val &= (1u64 << (size * 8)) - 1;
                }
                mem.barrier(self, BarrierKind::Dmb);
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Stlr { size, rt, rn } => {
                let addr = self.read_gpr_or_sp(rn);
                let value = self.read_gpr(rt);
                mem.barrier(self, BarrierKind::Dmb);
                if !self.try_store(mem, addr, size as usize, value) {
                    return true;
                }
                self.pc += 4;
            }
            // ── LSE atomics ────────────────────────────────────
            Instruction::Atomic {
                size,
                acquire,
                release,
                rs,
                op,
                rn,
                rt,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let operand = self.read_gpr(rs);
                match mem.atomic_rmw(self, addr, usize::from(size), operand, op) {
                    Ok(old) => {
                        if acquire || release {
                            mem.barrier(self, BarrierKind::Dmb);
                        }
                        self.write_gpr(rt, old);
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Cas {
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            } => {
                let addr = self.read_gpr_or_sp(rn);
                let expected = self.read_gpr(rs);
                let new = self.read_gpr(rt);
                match mem.compare_and_swap(self, addr, usize::from(size), expected, new) {
                    Ok(old) => {
                        if acquire || release {
                            mem.barrier(self, BarrierKind::Dmb);
                        }
                        self.write_gpr(rs, old);
                        self.pc += 4;
                    }
                    Err(fault) => self.take_access_fault(fault),
                }
            }
            Instruction::Ldapr { size, rt, rn } => {
                let addr = self.read_gpr_or_sp(rn);
                let Some(value) = self.try_load(mem, addr, usize::from(size)) else {
                    return true;
                };
                let mask = crate::isa::atomic::size_mask(size);
                mem.barrier(self, BarrierKind::Dmb);
                self.write_gpr(rt, value & mask);
                self.pc += 4;
            }
            // ── Cache maintenance ──────────────────────────────
            Instruction::CacheOp { op1, crm, op2, rt } => {
                if op1 == 3 && crm == 4 && op2 == 1 {
                    // DC ZVA: zero the 64-byte cache line containing Xt.
                    let va = self.read_gpr(rt);
                    if va & 63 != 0 {
                        self.take_access_fault(AccessFault::alignment(AccessType::Store, va));
                        return true;
                    }
                    let base = va & !63;
                    for offset in (0..64u64).step_by(8) {
                        if !self.try_store(mem, base + offset, 8, 0) {
                            return true;
                        }
                    }
                } else if crm == 5 || crm == 1 {
                    let va = if op2 == 1 {
                        Some(self.read_gpr(rt))
                    } else {
                        None
                    };
                    mem.invalidate_icache(self, va);
                }
                self.pc += 4;
            }

            _ => return false,
        }
        true
    }
}
