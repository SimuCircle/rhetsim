//! Interpreter instruction fetch and step loop for the RISC-V CPU.

use crate::csr;
use crate::decode::{decode, decode_compressed};
use crate::isa::{mmu, pmp, rvv_census};
use crate::machine::state::{priv_name, RiscvCpu};
use rhetsim_kit::diag::trace as trace_cat;

impl RiscvCpu {
    /// Re-fetch the instruction word at `self.pc` without taking traps.
    /// Used when translated code exits with an illegal-instruction trap so
    /// `mtval` carries the faulting encoding exactly as the interpreter does.
    pub(crate) fn fetch_raw_insn(&mut self) -> Option<u32> {
        let pa = self.translate(self.pc, mmu::AccessType::Fetch, 2).ok()?;
        let half = self.phys_read(pa, 2) as u16;
        if half & 0x3 != 0x3 {
            return Some(half as u32);
        }
        let hi_pa = if self.pc & 0xfff == 0xffe {
            self.translate(self.pc + 2, mmu::AccessType::Fetch, 2)
                .ok()?
        } else {
            pa + 2
        };
        Some(((self.phys_read(hi_pa, 2) as u32) << 16) | half as u32)
    }

    pub(crate) fn step_one_interp(&mut self) {
        let fetch_pa = match self.translate(self.pc, mmu::AccessType::Fetch, 2) {
            Ok(pa) => pa,
            Err(fault) => {
                self.take_trap(fault.cause, fault.tval);
                return;
            }
        };

        let half = self.phys_read(fetch_pa, 2) as u16;

        let (raw_insn, insn) = if half & 0x3 != 0x3 {
            if !self.cpu_type.has_compressed() {
                self.cur_raw = half as u32;
                self.illegal_insn();
                return;
            }
            self.insn_size = 2;
            (half as u32, decode_compressed(half))
        } else {
            self.insn_size = 4;
            let mode = self.effective_priv(mmu::AccessType::Fetch);
            // A 32-bit instruction crossing a page boundary needs its own
            // translation for the second halfword; physical pages are not
            // guaranteed to be contiguous.
            let hi_pa = if self.pc & 0xfff == 0xffe {
                match self.translate(self.pc + 2, mmu::AccessType::Fetch, 2) {
                    Ok(pa) => pa,
                    Err(fault) => {
                        self.take_trap(fault.cause, fault.tval);
                        return;
                    }
                }
            } else {
                fetch_pa + 2
            };
            if !pmp::check(&self.csr, mode, fetch_pa, 2, mmu::AccessType::Fetch)
                || !pmp::check(&self.csr, mode, hi_pa, 2, mmu::AccessType::Fetch)
            {
                self.take_trap(1, self.pc);
                return;
            }
            let raw = (self.phys_read(hi_pa, 2) as u32) << 16 | half as u32;
            (raw, decode(raw))
        };

        self.cur_raw = raw_insn;
        tracing::trace!(
            target: trace_cat::EXEC,
            step = self.insn_count,
            hart = self.csr.mhartid,
            pc = format_args!("0x{:08X}", self.pc),
            priv = %priv_name(self.priv_mode),
            insn = format_args!("0x{:08X}", raw_insn),
            decoded = ?insn,
            "exec"
        );

        self.execute(insn);
        self.regs[0] = 0;
        self.insn_count += 1;

        if tracing::enabled!(target: trace_cat::CPU, tracing::Level::TRACE) {
            use std::fmt::Write as _;
            let mut regs = String::with_capacity(32 * 18);
            for (idx, value) in self.regs.iter().enumerate().skip(1) {
                if idx > 1 {
                    regs.push(' ');
                }
                let _ = write!(regs, "x{idx}=0x{value:016X}");
            }
            tracing::trace!(
                target: trace_cat::CPU,
                step = self.insn_count,
                hart = self.csr.mhartid,
                pc = format_args!("0x{:08X}", self.pc),
                priv = %priv_name(self.priv_mode),
                regs = %regs,
                "cpu"
            );
        }
    }

    // ── Execute ───────────────────────────────────────────────

    pub(crate) fn set_rd(&mut self, rd: u8, val: u64) {
        if rd != 0 {
            self.regs[rd as usize] = val;
        }
    }

    /// Illegal-instruction trap carrying the faulting instruction bits in
    /// `stval`/`mtval` (required by the RT-Smart lazy vector-enable handler).
    pub(crate) fn illegal_insn(&mut self) {
        let raw = self.cur_raw;
        // A vector trap while VS is Off is the kernel's lazy-enable signal,
        // not a coverage gap; the retry (with VS on) is the one that counts.
        if matches!(raw & 0x7f, 0x07 | 0x27 | 0x57) && self.csr.mstatus & csr::MSTATUS_VS_MASK != 0
        {
            rvv_census::record_trap(raw, self.pc);
        }
        self.take_trap(2, raw as u64);
    }
}
