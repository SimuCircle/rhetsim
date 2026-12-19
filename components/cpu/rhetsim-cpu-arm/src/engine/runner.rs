//! Interpreter loop and JIT step driver for the AArch64 CPU.

use crate::engine::jit::{ArmHelperContext, ArmJitState, EXIT_SVC};
use crate::isa::decode::decode;
use crate::machine::state::ArmCpu;
use rhetsim_kit::error::OmniResult;

impl ArmCpu {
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

    pub(crate) fn exec_budget(&mut self, budget_ns: u64) -> OmniResult<u64> {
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
}
