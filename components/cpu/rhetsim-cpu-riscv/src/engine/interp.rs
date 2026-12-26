//! Interpreter instruction fetch and step loop for the RISC-V CPU.

use crate::cpu::ops::CpuOps;
use crate::cpu::state::RiscvCpu;
use crate::decode::{decode, decode_compressed};
use crate::engine::jit::JitEngine;
use crate::isa::arch::priv_name;
use crate::isa::arch::ArchState;
use crate::isa::memory::MemoryOps;
use crate::isa::mmu;
use crate::isa::pmp;
use rhetsim_kit::diag::trace as trace_cat;

impl RiscvCpu {
    /// Re-fetch the instruction word at `pc` without taking traps.
    /// Used when translated code exits with an illegal-instruction trap so
    /// `mtval` carries the faulting encoding exactly as the interpreter does.
    pub(crate) fn fetch_raw_insn(&mut self) -> Option<u32> {
        let (arch, mut ops) = self.split_for_isa();
        let pc = arch.pc;
        let pa = ops.translate(arch, pc, mmu::AccessType::Fetch, 2).ok()?;
        let half = ops.fetch_read(arch, pc, pa, 2).ok()? as u16;
        if half & 0x3 != 0x3 {
            return Some(half as u32);
        }
        let hi_pa = if pc & 0xfff == 0xffe {
            ops.translate(arch, pc.wrapping_add(2), mmu::AccessType::Fetch, 2)
                .ok()?
        } else {
            pa.checked_add(2)?
        };
        let hi = ops.fetch_read(arch, pc.wrapping_add(2), hi_pa, 2).ok()? as u32;
        Some((hi << 16) | half as u32)
    }

    pub(crate) fn step_one_interp(&mut self) {
        let (arch, mut ops) = self.split_for_isa();
        Self::step_one_interp_body(arch, &mut ops);
    }

    /// Interpret one instruction while a batched caller owns the JIT engine.
    pub(crate) fn step_one_interp_with_jit(&mut self, jit: &mut Option<JitEngine>) {
        let (arch, mut ops) = self.split_for_isa_with(jit);
        Self::step_one_interp_body(arch, &mut ops);
    }

    fn step_one_interp_body(arch: &mut ArchState, ops: &mut CpuOps<'_>) {
        let pc = arch.pc;
        let mode = arch.effective_priv(mmu::AccessType::Fetch);
        // Fast path: fetch an aligned 32-bit word in one bus access when it
        // stays inside the page and the translated physical address is aligned.
        // Fall back to the two-halfword path on any failure so boundary and
        // fault semantics stay identical.
        let fast_word = if pc & 0xfff <= 0xffc {
            match ops.translate(arch, pc, mmu::AccessType::Fetch, 4) {
                Ok(pa) if pa & 0x3 == 0 => {
                    ops.fetch_read(arch, pc, pa, 4).ok().map(|word| word as u32)
                }
                _ => None,
            }
        } else {
            None
        };
        let (half, hi_opt) = if let Some(word) = fast_word {
            let half = word as u16;
            let hi = (word & 0x3 == 0x3).then_some((word >> 16) as u16);
            (half, hi)
        } else {
            let fetch_pa = match ops.translate(arch, pc, mmu::AccessType::Fetch, 2) {
                Ok(pa) => pa,
                Err(fault) => {
                    let _ = arch.take_trap(fault.cause, fault.tval);
                    return;
                }
            };
            let half = match ops.fetch_read(arch, pc, fetch_pa, 2) {
                Ok(value) => value as u16,
                Err(_) => {
                    let _ = arch.take_trap(1, pc);
                    return;
                }
            };
            if half & 0x3 != 0x3 {
                (half, None)
            } else {
                // A 32-bit instruction crossing a page boundary needs its own
                // translation for the second halfword; physical pages are not
                // guaranteed to be contiguous.
                let hi_pa = if pc & 0xfff == 0xffe {
                    match ops.translate(arch, pc.wrapping_add(2), mmu::AccessType::Fetch, 2) {
                        Ok(pa) => pa,
                        Err(fault) => {
                            let _ = arch.take_trap(fault.cause, fault.tval);
                            return;
                        }
                    }
                } else {
                    let Some(hi_pa) = fetch_pa.checked_add(2) else {
                        let _ = arch.take_trap(1, pc);
                        return;
                    };
                    hi_pa
                };
                if !pmp::check(&arch.csr, mode, fetch_pa, 2, mmu::AccessType::Fetch)
                    || !pmp::check(&arch.csr, mode, hi_pa, 2, mmu::AccessType::Fetch)
                {
                    let _ = arch.take_trap(1, pc);
                    return;
                }
                let hi = match ops.fetch_read(arch, pc.wrapping_add(2), hi_pa, 2) {
                    Ok(value) => value as u16,
                    Err(_) => {
                        let _ = arch.take_trap(1, pc);
                        return;
                    }
                };
                (half, Some(hi))
            }
        };

        let (raw_insn, insn) = if half & 0x3 != 0x3 {
            if !arch.cpu_type.has_compressed() || !arch.csr.has_compressed() {
                arch.cur_raw = half as u32;
                let _ = arch.illegal_insn();
                return;
            }
            arch.insn_size = 2;
            (half as u32, decode_compressed(half))
        } else {
            arch.insn_size = 4;
            let raw =
                (u32::from(hi_opt.expect("32-bit instruction hi half")) << 16) | u32::from(half);
            (raw, decode(raw))
        };

        arch.cur_raw = raw_insn;
        tracing::trace!(
            target: trace_cat::EXEC,
            step = arch.insn_count,
            hart = arch.csr.mhartid,
            pc = format_args!("0x{:08X}", arch.pc),
            priv = %priv_name(arch.priv_mode),
            insn = format_args!("0x{:08X}", raw_insn),
            decoded = ?insn,
            "exec"
        );

        arch.execute(ops, insn);
        arch.regs[0] = 0;
        arch.insn_count += 1;

        if tracing::enabled!(target: trace_cat::CPU, tracing::Level::TRACE) {
            use std::fmt::Write as _;
            let mut regs = String::with_capacity(32 * 18);
            for (idx, value) in arch.regs.iter().enumerate().skip(1) {
                if idx > 1 {
                    regs.push(' ');
                }
                let _ = write!(regs, "x{idx}=0x{value:016X}");
            }
            tracing::trace!(
                target: trace_cat::CPU,
                step = arch.insn_count,
                hart = arch.csr.mhartid,
                pc = format_args!("0x{:08X}", arch.pc),
                priv = %priv_name(arch.priv_mode),
                regs = %regs,
                "cpu"
            );
        }
    }
}
