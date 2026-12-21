//! Branch, address-generation, system, and undefined-instruction execution.

use super::*;

impl ArchState {
    pub(super) fn execute_system(&mut self, mem: &mut dyn MemoryOps, insn: Instruction) -> bool {
        match insn {
            // ── Branches ───────────────────────────────────────
            Instruction::B { offset } => {
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Bl { offset } => {
                self.x[30] = self.pc + 4;
                self.pc = self.pc.wrapping_add(offset as u64);
            }
            Instruction::Br { rn } => {
                self.pc = self.read_gpr(rn);
            }
            Instruction::Blr { rn } => {
                let target = self.read_gpr(rn);
                self.x[30] = self.pc + 4;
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
            Instruction::TestBranch {
                is_64,
                nz,
                bit,
                rt,
                offset,
            } => {
                let value = if is_64 {
                    self.read_gpr(rt)
                } else {
                    self.read_gpr(rt) & 0xFFFF_FFFF
                };
                let set = (value >> bit) & 1 != 0;
                if set == nz {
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
            Instruction::Svc { imm } => {
                self.take_svc(imm);
            }
            Instruction::Brk { imm } => {
                self.take_brk(imm);
            }
            Instruction::Mrs { rt, sysreg } => {
                if !self.known_sysreg(sysreg)
                    || !self.sysregs.access_allowed(sysreg, self.pstate.el, false)
                {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, true));
                    return true;
                }
                let Some(val) = self.read_sysreg_value(mem, sysreg) else {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, true));
                    return true;
                };
                self.write_gpr(rt, val);
                self.pc += 4;
            }
            Instruction::Msr { rt, sysreg } => {
                if !self.known_sysreg(sysreg)
                    || !self.sysregs.access_allowed(sysreg, self.pstate.el, true)
                {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, false));
                    return true;
                }
                let val = self.read_gpr(rt);
                if !self.write_sysreg_value(mem, sysreg, val) {
                    self.take_sysreg_trap(sysreg::trapped_sysreg_iss(sysreg, rt, false));
                    return true;
                }
                self.pc += 4;
            }
            Instruction::Eret => {
                if self.pstate.el == ExceptionLevel::El0 {
                    self.take_undefined_instruction();
                    return true;
                }
                let target = self.sysregs.elr_el1;
                if self.apply_eret_from_spsr() {
                    self.pc = target;
                } else {
                    self.take_undefined_instruction();
                }
            }
            Instruction::DaifSet { imm } => {
                self.pstate.daif |= u32::from(imm) << 6;
                self.pc += 4;
            }
            Instruction::DaifClr { imm } => {
                self.pstate.daif &= !(u32::from(imm) << 6);
                self.pc += 4;
            }
            Instruction::Barrier { kind } => {
                mem.barrier(self, kind);
                self.pc += 4;
            }
            Instruction::Clrex => {
                self.exclusive = None;
                self.pc += 4;
            }
            Instruction::Tlbi { crm, op2, rt } => {
                if self.pstate.el == ExceptionLevel::El0 {
                    self.take_undefined_instruction();
                    return true;
                }
                let operand = self.read_gpr(rt);
                let asid = (operand >> 48) as u16;
                let va_field = (operand & 0x0000_0FFF_FFFF_FFFF) << 12;
                // The TLBI VA operand carries VA[55:12]; sign-extend bit 55
                // to recover the canonical 64-bit virtual address.
                let va = (((va_field << 8) as i64) >> 8) as u64;
                let op = match (crm, op2) {
                    (7 | 3, 0) | (7 | 3, 4) | (7 | 3, 6) => TlbInvalidation::All,
                    (7 | 3, 1) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: false,
                        last_level: false,
                    },
                    (7 | 3, 2) => TlbInvalidation::Asid(asid),
                    (7 | 3, 3) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: true,
                        last_level: false,
                    },
                    (7 | 3, 5) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: false,
                        last_level: true,
                    },
                    (7 | 3, 7) => TlbInvalidation::Va {
                        va,
                        asid,
                        all_asids: true,
                        last_level: true,
                    },
                    _ => TlbInvalidation::All,
                };
                mem.invalidate_tlb(self, op);
                self.pc += 4;
            }
            Instruction::Nop => {
                self.pc += 4;
            }
            Instruction::Wfi => match mem.wfi(self) {
                StepOutcome::Halt => self.halted = true,
                _ => {
                    self.wfi = true;
                    self.wfi_pulse = true;
                    self.pc += 4;
                }
            },
            Instruction::Unknown(_) => {
                self.take_undefined_instruction();
            }

            _ => return false,
        }
        true
    }
}
