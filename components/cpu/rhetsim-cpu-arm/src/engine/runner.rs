//! Interpreter loop and JIT step driver for the AArch64 CPU.

use crate::cpu::state::ArmCpu;
use crate::engine::jit::{
    ArmHelperContext, ArmJitState, EXIT_FAULT, EXIT_SVC, EXIT_UNDEFINED, EXIT_WFI,
};
use crate::isa::arch::ExceptionLevel;
use crate::isa::decode::{decode, Instruction};
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::AccessType;
use rhetsim_kit::error::RhetResult;

impl ArmCpu {
    fn step(&mut self) {
        if self.check_interrupt() {
            self.arch.insn_count += 1;
            return;
        }
        let before_esr = self.arch.sysregs.esr_el1;
        let was_halted = self.arch.halted;
        self.execute_one_instruction();
        if self.arch.sysregs.esr_el1 != before_esr || (!was_halted && self.arch.halted) {
            self.exceptions += 1;
        }
    }

    pub(crate) fn execute_one_instruction(&mut self) {
        let pc = self.arch.pc;
        let raw = {
            let (state, mut ops) = self.split_for_isa();
            match ops.instruction_fetch(state, pc) {
                Ok(raw) => raw,
                Err(fault) => {
                    state.take_access_fault(fault);
                    state.insn_count += 1;
                    return;
                }
            }
        };
        let insn = decode(raw);
        self.arch.cur_raw = raw;
        let (state, mut ops) = self.split_for_isa();
        state.execute(&mut ops, insn);
        state.insn_count += 1;
    }

    fn jit_load(cpu_ptr: *mut u8, addr: u64, size: usize, fault_out: *mut u64) -> u64 {
        // SAFETY: generated code passes the live `cpu_ptr` from the shared
        // `HelperContext`; `jit_step` moves the engine out of the CPU so no
        // other reference to the CPU is live across the call.
        let cpu = unsafe { &mut *(cpu_ptr as *mut ArmCpu) };
        match cpu.mem_read_checked(addr, size, AccessType::Load, addr) {
            Ok(value) => value,
            Err(fault) => {
                cpu.jit_fault = Some(fault);
                // SAFETY: `fault_out` is the host-owned fault slot.
                unsafe {
                    *fault_out = 1;
                }
                0
            }
        }
    }

    fn jit_store(cpu_ptr: *mut u8, addr: u64, size: usize, value: u64, fault_out: *mut u64) -> u64 {
        // SAFETY: same pointer/lifetime contract as `jit_load`.
        let cpu = unsafe { &mut *(cpu_ptr as *mut ArmCpu) };
        match cpu.mem_write_checked(addr, size, value, AccessType::Store, addr) {
            Ok(()) => 0,
            Err(fault) => {
                cpu.jit_fault = Some(fault);
                // SAFETY: `fault_out` is the host-owned fault slot.
                unsafe {
                    *fault_out = 1;
                }
                1
            }
        }
    }

    fn jit_allowed(&self) -> bool {
        self.jit.is_some()
            && self.arch.pstate.el == ExceptionLevel::El1
            && self.arch.sysregs.sctlr_el1 & 1 == 0
            && self.arch.sysregs.cntp_ctl_el0 & 1 == 0
            && self.arch.sysregs.cntv_ctl_el0 & 1 == 0
            && self.arch.exclusive.is_none()
    }

    fn jit_step(&mut self, max_insns: u64) -> bool {
        if !self.jit_allowed() {
            return false;
        }
        // Move the engine out of the CPU so generated-code helpers can
        // reconstruct `&mut ArmCpu` without aliasing `&mut ArmJitEngine`.
        let mut jit = match self.jit.take() {
            Some(jit) => jit,
            None => return false,
        };
        let mut state = ArmJitState {
            regs: self.arch.x,
            sp: self.arch.sp(),
            pc: self.arch.pc,
            nzcv: self.arch.pstate.nzcv as u64,
            daif: self.arch.pstate.daif as u64,
            vbar_el1: self.arch.sysregs.vbar_el1,
            elr_el1: self.arch.sysregs.elr_el1,
            spsr_el1: self.arch.sysregs.spsr_el1,
            eret_applied: 0,
            exit_reason: 0,
            exit_pc: 0,
            insn_count: 0,
        };
        // Finish every `&mut self` access before forming the raw CPU pointer.
        // The engine/helper context are locals, and `self` is not touched
        // again until `execute_bounded` returns; helpers and the fetch closure
        // dereference `self_ptr` sequentially.
        self.jit_fault = None;
        // SAFETY: `self` outlives `jit.execute_bounded`; no Rust reference to
        // `self` is live while the raw pointer is used.
        let self_ptr = self as *mut ArmCpu as *mut u8;
        let mut context = ArmHelperContext::new(self_ptr, Self::jit_load, Self::jit_store);
        let fetch = |pc: u64| -> Result<u64, (u64, u64)> {
            // SAFETY: called synchronously while compiling a block; the
            // engine is a local variable and no CPU reference aliases it.
            let cpu = unsafe { &*(self_ptr as *const ArmCpu) };
            cpu.mem_read_checked(pc, 4, AccessType::Fetch, pc)
                .map_err(|_| (0u64, pc))
        };
        let ok = jit.execute_bounded(&mut state, &mut context, &fetch, max_insns);
        self.jit = Some(jit);
        if !ok {
            return false;
        }
        self.arch.x = state.regs;
        self.arch.set_active_sp(state.sp);
        self.arch.pc = state.pc;
        self.arch.pstate.nzcv = state.nzcv as u32;
        self.arch.pstate.daif = state.daif as u32;
        self.arch.sysregs.vbar_el1 = state.vbar_el1;
        self.arch.sysregs.elr_el1 = state.elr_el1;
        self.arch.sysregs.spsr_el1 = state.spsr_el1;
        self.arch.insn_count += state.insn_count;
        if state.eret_applied != 0 {
            self.arch.apply_spsr_mode();
        }
        if state.exit_reason == EXIT_FAULT {
            self.arch.pc = state.exit_pc;
            if let Some(fault) = self.jit_fault.take() {
                self.exceptions += 1;
                self.arch.take_access_fault(fault);
            }
        } else if state.exit_reason == EXIT_SVC {
            self.exceptions += 1;
            match self.mem_read_checked(self.arch.pc, 4, AccessType::Fetch, self.arch.pc) {
                Ok(raw) => {
                    let raw = raw as u32;
                    self.arch.cur_raw = raw;
                    match decode(raw) {
                        Instruction::Svc { imm } => self.arch.take_svc(imm),
                        _ => self.arch.take_undefined_instruction(),
                    }
                }
                Err(fault) => self.arch.take_access_fault(fault),
            }
        } else if state.exit_reason == EXIT_WFI {
            self.arch.wfi = true;
            self.arch.wfi_pulse = true;
        } else if state.exit_reason == EXIT_UNDEFINED {
            self.exceptions += 1;
            self.arch.take_undefined_instruction();
        }
        true
    }

    pub(crate) fn exec_budget(&mut self, budget_ns: u64) -> RhetResult<u64> {
        let mut executed = 0u64;
        while executed < budget_ns && !self.halted {
            if !self.poll_spin_table_release()? {
                return Ok(executed);
            }
            if self.check_interrupt() {
                executed += 1;
                continue;
            }
            let before = self.arch.insn_count;
            self.arch.wfi_pulse = false;
            let remaining = budget_ns.saturating_sub(executed).max(1);
            let used_jit = self.jit_step(remaining);
            if !used_jit {
                self.step();
            }
            let ran = self.arch.insn_count - before;
            executed += ran.max(1);
            // Stop at the WFI boundary so the hart parks before executing past
            // it (and disabling interrupts again).
            if self.arch.wfi_pulse {
                break;
            }
        }
        Ok(executed)
    }
}
