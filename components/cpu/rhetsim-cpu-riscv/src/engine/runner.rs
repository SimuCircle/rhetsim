//! JIT runner, fetch/execute loop and execution-backend implementation.

use crate::cpu::memory::access_world;
use crate::cpu::ops::{fence_i_impl, invalidate_code_impl};
use crate::cpu::state::RiscvCpu;
use crate::csr::{self, CsrFile};
use crate::engine::jit::{
    FastTlbEntry, HelperContext, JitCpuState, EXIT_BLOCK_END, FAST_TLB_FLAG_PMP_PAGE,
    FAST_TLB_FLAG_READ, FAST_TLB_FLAG_WORLD_NORMAL, FAST_TLB_FLAG_WORLD_SECURE,
    FAST_TLB_FLAG_WRITE, FAST_TLB_SIZE, MAX_TB_INSNS,
};
use crate::isa::arch::priv_name;
use crate::isa::arch::FastTlb;
use crate::isa::fp_math;
use crate::isa::mmu;
use crate::isa::pmp;
use rhetsim_kit::backend::execution::ExecutionBackend;
use rhetsim_kit::diag::trace as trace_cat;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::MemAccessKind;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::Unit;
use std::sync::atomic::Ordering;

impl RiscvCpu {
    /// Drop local translated code after a FENCE.I and publish the change so
    /// other harts invalidate their caches at the next interrupt poll.
    pub(crate) fn fence_i(&mut self) {
        fence_i_impl(&mut self.mttcg, &mut self.jit);
    }

    /// A remote FENCE.I bumps the shared epoch; drop this hart's cached blocks
    /// when the epoch changed since the last interrupt poll.
    fn maybe_invalidate_remote_code(&mut self) {
        let current = match &self.mttcg {
            Some(ctx) => ctx.fence_epoch.load(Ordering::Acquire),
            None => return,
        };
        let stale = match &self.mttcg {
            Some(ctx) => current != ctx.last_fence_epoch,
            None => false,
        };
        if !stale {
            return;
        }
        if let Some(ctx) = &mut self.mttcg {
            ctx.last_fence_epoch = current;
        }
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_all();
        }
    }

    // ── JIT helpers ────────────────────────────────────────────

    /// Install a direct-memory fast-TLB entry when the whole guest page is
    /// backed by the validated single-hart DRAM handle and allowed by
    /// MMU/PMP/MemBus permissions for this access and security world.
    fn fill_fast_tlb(&self, tlb: &FastTlb, va: u64, pa: u64, access: mmu::AccessType) {
        let Some(direct) = self.direct_memory else {
            return;
        };
        if self.mttcg.is_some() {
            return;
        }
        let page = pa & !0xFFF;
        // A fast-TLB entry covers a whole 4 KiB page. Only install it when
        // PMP grants the access type for the entire page; pages with
        // sub-page PMP rules must keep taking the checked slow path.
        let mode = self.effective_priv(access);
        if !pmp::check(&self.csr, mode, page, 0x1000, access) {
            return;
        }
        let (kind, flag) = match access {
            mmu::AccessType::Load => (MemAccessKind::Read, FAST_TLB_FLAG_READ),
            mmu::AccessType::Store => (MemAccessKind::Write, FAST_TLB_FLAG_WRITE),
            _ => return,
        };
        let world = access_world(self.priv_mode);
        let Some(host_page) =
            self.bus
                .direct_page_host_addr(direct, page, kind, self.initiator, world)
        else {
            return;
        };
        let va_page = va >> 12;
        let addend = host_page.wrapping_sub(va_page << 12);
        let mut flags = flag | FAST_TLB_FLAG_PMP_PAGE;
        flags |= match world {
            SecurityWorld::Secure => FAST_TLB_FLAG_WORLD_SECURE,
            _ => FAST_TLB_FLAG_WORLD_NORMAL,
        };
        let idx = (va_page as usize) & (FAST_TLB_SIZE - 1);
        let entry = FastTlbEntry {
            tag: va_page,
            addend,
            flags,
            aux: pa >> 12,
        };
        // SAFETY: entries are interior-mutable storage shared with JIT code;
        // this hart is executing on its own thread and no JIT block is using
        // the slot concurrently.
        unsafe {
            std::ptr::write(tlb.entry_ptr(idx), entry);
        }
    }

    fn jit_load(cpu_ptr: *mut u8, va: u64, size: usize, fault_out: *mut u64) -> u64 {
        // SAFETY: generated code passes the live `cpu_ptr` from the
        // `HelperContext`; `jit_step` moves the engine out of the CPU and
        // keeps FP state in a local array, so no other Rust reference to the
        // CPU is live across this helper call. `fault_out` points to the
        // host-owned fault slot.
        let cpu = unsafe { &mut *(cpu_ptr as *mut RiscvCpu) };
        cpu.slow_loads += 1;
        let segments = match cpu.translate_segments(va, mmu::AccessType::Load, size as u64) {
            Ok(segments) => segments,
            Err(f) => {
                cpu.jit_fault = Some((f.cause, f.tval));
                // SAFETY: `fault_out` is the host-owned fault slot (see the
                // jit_load/jit_store pointer contract).
                unsafe {
                    *fault_out = 1;
                }
                return 0;
            }
        };
        let value = match cpu.read_segments(&segments) {
            Ok(value) => value,
            Err(_) => {
                cpu.jit_fault = Some((5, va));
                // SAFETY: `fault_out` is the host-owned fault slot.
                unsafe {
                    *fault_out = 1;
                }
                return 0;
            }
        };
        if segments.len() == 1 {
            if let Some(pa) = segments.first_pa() {
                cpu.fill_fast_tlb(&cpu.read_fast_tlb, va, pa, mmu::AccessType::Load);
            }
        }
        cpu.sync_fast_tlb();
        value
    }

    fn jit_store(cpu_ptr: *mut u8, va: u64, size: usize, val: u64, fault_out: *mut u64) -> u64 {
        // SAFETY: same pointer/lifetime contract as `jit_load`.
        let cpu = unsafe { &mut *(cpu_ptr as *mut RiscvCpu) };
        cpu.slow_stores += 1;
        let segments = match cpu.translate_segments(va, mmu::AccessType::Store, size as u64) {
            Ok(segments) => segments,
            Err(f) => {
                cpu.jit_fault = Some((f.cause, f.tval));
                // SAFETY: `fault_out` is the host-owned fault slot (see the
                // jit_load/jit_store pointer contract).
                unsafe {
                    *fault_out = 1;
                }
                return 1;
            }
        };
        if cpu.write_segments_reserved(&segments, val).is_err() {
            cpu.jit_fault = Some((7, va));
            // SAFETY: `fault_out` is the host-owned fault slot.
            unsafe {
                *fault_out = 1;
            }
            return 1;
        }
        if segments.len() == 1 {
            if let Some(pa) = segments.first_pa() {
                cpu.fill_fast_tlb(&cpu.write_fast_tlb, va, pa, mmu::AccessType::Store);
            }
        }
        cpu.sync_fast_tlb();
        0
    }

    fn jit_cbo_zero(cpu_ptr: *mut u8, base: u64, fault_out: *mut u64) -> u64 {
        // SAFETY: same pointer/lifetime contract as `jit_load`.
        let cpu = unsafe { &mut *(cpu_ptr as *mut RiscvCpu) };
        let base = base & !0x3F;
        for offset in (0..64).step_by(8) {
            let va = base + offset;
            let segments = match cpu.translate_segments(va, mmu::AccessType::Store, 8) {
                Ok(segments) => segments,
                Err(f) => {
                    cpu.jit_fault = Some((f.cause, f.tval));
                    // SAFETY: `fault_out` is the host-owned fault slot from
                    // the helper context.
                    unsafe {
                        *fault_out = 1;
                    }
                    return 1;
                }
            };
            if cpu.write_segments_reserved(&segments, 0).is_err() {
                cpu.jit_fault = Some((7, va));
                // SAFETY: `fault_out` is the host-owned fault slot.
                unsafe {
                    *fault_out = 1;
                }
                return 1;
            }
        }
        0
    }

    fn jit_step(&mut self, max_insns: u64) -> bool {
        // Move the engine out of the CPU so generated-code helpers can
        // reconstruct `&mut RiscvCpu` without aliasing `&mut JitEngine`.
        let mut jit = match self.jit.take() {
            Some(jit) => jit,
            None => return false,
        };

        // FP registers live in a local array during block execution so the
        // `fregs` raw pointer never aliases a reconstructed `&mut RiscvCpu`.
        let mut fregs = self.fregs;
        let mut state = JitCpuState {
            regs: self.regs,
            pc: self.pc,
            exit_reason: 0,
            exit_pc: 0,
            _pad: 0,
            insn_count: 0,
            raw_insn: 0,
            fregs: fregs.as_mut_ptr(),
            fcsr: self.csr.fcsr as u64,
            fp_dirty: 0,
            fs: self.csr.mstatus & csr::MSTATUS_FS_MASK,
            reservation_active: u64::from(self.arch.reservation.is_some()),
        };

        // Snapshot every `&mut self` field needed by the run before taking a
        // raw pointer to the CPU. The engine and helper context are locals, so
        // `self` is not accessed again until `execute_bounded` returns; all
        // helper/fetch accesses use `self_ptr` sequentially.
        let priv_mode = self.priv_mode;
        let satp = self.csr.satp;
        self.jit_fault = None;
        let read_tlb = self.read_fast_tlb.as_ptr() as *mut std::ffi::c_void;
        let write_tlb = self.write_fast_tlb.as_ptr() as *mut std::ffi::c_void;

        // SAFETY: `self` outlives `jit.execute_bounded`; the engine was moved
        // into a local variable and no Rust reference to `self` is used until
        // the call returns. Helpers and `fetch_fn` dereference `self_ptr`
        // one call at a time.
        let self_ptr = self as *mut RiscvCpu as *mut u8;
        let mut helper_ctx = HelperContext::new(self_ptr, Self::jit_load, Self::jit_store);
        helper_ctx.read_tlb = read_tlb;
        helper_ctx.write_tlb = write_tlb;
        helper_ctx.cbo_zero_fn = Self::jit_cbo_zero;

        let fetch_fn = |pc: u64| -> Result<u64, (u64, u64)> {
            // SAFETY: called synchronously by `jit.execute_bounded` while
            // compiling a block; the engine is a local variable and no other
            // CPU reference is live.
            let cpu = unsafe { &mut *(self_ptr as *mut RiscvCpu) };
            let pa = match cpu.translate(pc, mmu::AccessType::Fetch, 2) {
                Ok(pa) => pa,
                Err(fault) => return Err((fault.cause, fault.tval)),
            };
            let lo = match cpu.phys_read_checked(pa, 2) {
                Ok(value) => value as u16,
                Err(_) => return Err((1, pc)),
            };
            if lo & 0x3 != 0x3 {
                Ok(lo as u64)
            } else {
                // A 32-bit instruction crossing a page boundary needs its own
                // translation for the second halfword; physical pages are not
                // guaranteed to be contiguous.
                let hi_pa = if pc & 0xfff == 0xffe {
                    match cpu.translate(pc.wrapping_add(2), mmu::AccessType::Fetch, 2) {
                        Ok(hi_pa) => hi_pa,
                        Err(fault) => return Err((fault.cause, fault.tval)),
                    }
                } else {
                    pa.checked_add(2).ok_or((1, pc))?
                };
                let mode = cpu.effective_priv(mmu::AccessType::Fetch);
                if !pmp::check(&cpu.csr, mode, pa, 2, mmu::AccessType::Fetch)
                    || !pmp::check(&cpu.csr, mode, hi_pa, 2, mmu::AccessType::Fetch)
                {
                    return Err((1, pc));
                }
                let hi = match cpu.phys_read_checked(hi_pa, 2) {
                    Ok(value) => value as u16,
                    Err(_) => return Err((1, pc)),
                };
                Ok(((hi as u64) << 16) | lo as u64)
            }
        };

        let ok = jit.execute_bounded(
            &mut state,
            &mut helper_ctx,
            priv_mode,
            satp,
            &fetch_fn,
            max_insns,
        );
        self.jit = Some(jit);
        if !ok {
            return false;
        }

        self.apply_jit_exit(&state, fregs);
        true
    }

    /// Commit a finished JIT block's state to the CPU and perform the
    /// architectural exit-reason handling. Shared by V1 `jit_step` and
    /// the V2 batched executor.
    fn apply_jit_exit(&mut self, state: &JitCpuState, fregs: [u64; 32]) {
        // FP registers were updated in place through `state.fregs`; the
        // control/status register travels by value.
        self.fregs = fregs;
        self.csr.fcsr = state.fcsr as u32;
        if state.fp_dirty != 0 {
            self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
            // Translation blocks leave round-to-nearest set per operation; a
            // stray host flag (from min/max/compare) must not leak.
            fp_math::reset_host();
        }
        self.regs = state.regs;
        self.regs[0] = 0;
        self.insn_count += state.insn_count;

        match state.exit_reason {
            3 => {
                // BLOCK_END: normal exit, pc already set
                self.pc = state.pc;
            }
            1 => {
                // ECALL
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                let cause = match self.priv_mode {
                    0 => 8,
                    1 => 9,
                    3 => 11,
                    _ => 8,
                };
                self.take_trap(cause, 0);
            }
            2 => {
                // TRAP (unknown instruction): re-fetch the encoding so the
                // illegal-instruction trap reports mtval the same way the
                // interpreter does.
                self.pc = state.exit_pc;
                if let Some(raw) = self.fetch_raw_insn() {
                    self.cur_raw = raw;
                }
                self.illegal_insn();
            }
            4 => {
                // CSR — fall back to interpreter for this instruction
                self.pc = state.exit_pc;
                self.step_one_interp();
            }
            5 => {
                // MRET
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                self.insn_count += 1;
                if self.priv_mode != csr::PRV_M {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    let before_priv = self.effective_priv(mmu::AccessType::Load);
                    let (pc, mode) = self.csr.mret();
                    self.arch.reservation = None;
                    self.trace_trap_return("mret", pc, mode);
                    self.pc = pc;
                    self.enter_priv(mode);
                    self.flush_translation_if_priv_changed(before_priv);
                }
            }
            6 => {
                // SRET
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                self.insn_count += 1;
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TSR != 0)
                {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    let before_priv = self.effective_priv(mmu::AccessType::Load);
                    let (pc, mode) = self.csr.sret();
                    self.arch.reservation = None;
                    self.trace_trap_return("sret", pc, mode);
                    self.pc = pc;
                    self.enter_priv(mode);
                    self.flush_translation_if_priv_changed(before_priv);
                }
            }
            7 => {
                // WFI
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                self.insn_count += 1;
                if self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TW != 0 {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    self.wfi = true;
                    self.wfi_pulse = true;
                    self.pc = self.pc.wrapping_add(4); // WFI is always 4 bytes
                }
            }
            8 => {
                // SFENCE — flush translation caches and drop local translated
                // blocks so a later fetch re-translates through the updated
                // page tables. This is local to this hart: unlike FENCE.I it
                // does not publish a remote fence epoch.
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                self.insn_count += 1;
                if self.priv_mode < csr::PRV_S
                    || (self.priv_mode == csr::PRV_S && self.csr.mstatus & csr::MSTATUS_TVM != 0)
                {
                    self.cur_raw = state.raw_insn as u32;
                    self.illegal_insn();
                } else {
                    self.pc = self.pc.wrapping_add(4);
                    self.sfence_count += 1;
                    let raw = state.raw_insn as u32;
                    let rs1 = ((raw >> 15) & 0x1F) as usize;
                    let va_val = if rs1 == 0 { 0 } else { self.regs[rs1] };
                    let leaf_mask = if va_val != 0 {
                        self.tlb.page_mask_covering(va_val).or_else(|| {
                            crate::cpu::memory::sfence_page_mask_mem(
                                &self.arch,
                                &self.bus,
                                self.initiator,
                                va_val,
                            )
                        })
                    } else {
                        None
                    };
                    self.tlb.flush();
                    self.flush_fast_tlb();
                    if va_val != 0 {
                        if let Some(mask) = leaf_mask {
                            let base = va_val & !mask;
                            let end = base.saturating_add(mask).saturating_add(1);
                            if let Some(jit) = self.jit.as_mut() {
                                jit.invalidate_pc_range(base.saturating_sub(4), end);
                            }
                        } else {
                            invalidate_code_impl(&mut self.jit);
                        }
                    } else {
                        invalidate_code_impl(&mut self.jit);
                    }
                }
            }
            9 => {
                // AMO — fall back to interpreter
                self.pc = state.exit_pc;
                self.step_one_interp();
            }
            10 => {
                // FENCE.I
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                self.pc = self.pc.wrapping_add(4);
                self.insn_count += 1;
                self.fence_i();
            }
            11 => {
                // EBREAK
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                let pc = self.pc;
                let _ = self.take_trap(3, pc);
            }
            12 => {
                // JIT data-access fault: re-deliver the pending page fault
                // (epc is the faulting instruction, set by the block exit).
                self.pc = state.exit_pc;
                if let Some((cause, tval)) = self.jit_fault.take() {
                    self.take_trap(cause, tval);
                }
            }
            13 => {
                // FENCE — emitted as an exit only in MTTCG mode so the guest
                // barrier becomes a host SeqCst fence.
                self.pc = state.exit_pc;
                self.cur_raw = state.raw_insn as u32;
                self.insn_count += 1;
                self.pc = self.pc.wrapping_add(4);
                std::sync::atomic::fence(Ordering::SeqCst);
            }
            _ => {
                self.pc = state.pc;
            }
        }
    }
}

impl RiscvCpu {
    /// Parse a pre-UnitSnapshot `ExecutionBackend::save_state` blob.
    ///
    /// Only explicitly known historical layouts are accepted; there is no
    /// speculative slicing at guessed offsets.
    fn load_legacy_state(&mut self, data: &[u8]) -> RhetResult<()> {
        const HEADER: usize = 32 * 8 + 8 + 1;
        const PRIV_OFFSET: usize = HEADER;
        const CSR_OFFSET: usize = PRIV_OFFSET + 1;
        /// Historical `CsrFile::save()` field counts.
        const CSR_FIELDS: [usize; 9] = [8, 17, 19, 20, 23, 87, 106, 109, 110];
        const FREG_BYTES: usize = 32 * 8;

        if data.len() < HEADER {
            return Err(RhetError::SnapshotError("riscv state too short".into()));
        }
        let read = |offset: usize| -> u64 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&data[offset..offset + 8]);
            u64::from_le_bytes(bytes)
        };

        if data.len() == HEADER {
            // Original M-mode-only layout: registers, PC and halted flag.
            for (index, reg) in self.regs.iter_mut().enumerate() {
                *reg = read(index * 8);
            }
            self.regs[0] = 0;
            self.pc = read(256);
            self.halted = data[264] != 0;
            self.after_state_load();
            return Ok(());
        }

        let priv_mode = data[PRIV_OFFSET];
        if !matches!(priv_mode, csr::PRV_U | csr::PRV_S | csr::PRV_M) {
            return Err(RhetError::SnapshotError(format!(
                "riscv legacy state has invalid privilege mode {priv_mode}"
            )));
        }
        let payload = &data[CSR_OFFSET..];
        let mut layout = None;
        for fields in CSR_FIELDS {
            let csr_len = fields * 8;
            if payload.len() == csr_len {
                layout = Some((csr_len, false));
                break;
            }
            if payload.len() == csr_len + FREG_BYTES {
                layout = Some((csr_len, true));
                break;
            }
        }
        let Some((csr_len, has_fregs)) = layout else {
            return Err(RhetError::SnapshotError(format!(
                "riscv legacy state length {} is not a recognized layout",
                data.len()
            )));
        };

        for (index, reg) in self.regs.iter_mut().enumerate() {
            *reg = read(index * 8);
        }
        self.regs[0] = 0;
        self.pc = read(256);
        self.halted = data[264] != 0;
        self.priv_mode = priv_mode;
        self.insn_size = 4;
        self.insn_count = 0;
        self.idle_time = 0;
        self.vregs = [[0; 2]; 32];
        self.fregs = [0; 32];
        self.reservation = None;
        self.wfi = false;
        self.wfi_pulse = false;
        self.suppress_instret = false;
        self.cur_raw = 0;
        let hartid = self.csr.mhartid;
        self.csr = CsrFile::new_with_type(hartid, self.cpu_type);
        self.csr.load(&payload[..csr_len]);
        if has_fregs {
            let fp_payload = &payload[csr_len..];
            for (index, reg) in self.fregs.iter_mut().enumerate() {
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&fp_payload[index * 8..index * 8 + 8]);
                *reg = u64::from_le_bytes(bytes);
            }
        }
        self.csr.vstart = 0;
        self.csr.vl = 0;
        self.csr.vtype = 0;
        self.csr.vcsr = 0;
        self.after_state_load();
        Ok(())
    }
}

impl RiscvCpu {
    fn new_jit_state(&self, fregs: &mut [u64; 32]) -> JitCpuState {
        *fregs = self.fregs;
        JitCpuState {
            regs: self.regs,
            pc: self.pc,
            exit_reason: 0,
            exit_pc: 0,
            _pad: 0,
            insn_count: 0,
            raw_insn: 0,
            fregs: fregs.as_mut_ptr(),
            fcsr: self.csr.fcsr as u64,
            fp_dirty: 0,
            fs: self.csr.mstatus & csr::MSTATUS_FS_MASK,
            reservation_active: u64::from(self.arch.reservation.is_some()),
        }
    }

    /// Commit register/FP state to the CPU for an interpreter fallback step.
    fn commit_jit_registers(&mut self, state: &JitCpuState, fregs: [u64; 32]) {
        self.fregs = fregs;
        self.csr.fcsr = state.fcsr as u32;
        if state.fp_dirty != 0 {
            self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
            fp_math::reset_host();
        }
        self.regs = state.regs;
        self.regs[0] = 0;
        self.pc = state.pc;
    }

    /// JIT V2 batched execution: keeps the JIT state and helper context alive
    /// across consecutive `EXIT_BLOCK_END` translations instead of rebuilding
    /// them for every block. Non-block-end exits and interpreter fallbacks
    /// synchronize back to the CPU and reuse the existing exit handling.
    fn exec_jit_v2(&mut self, budget_ns: u64) -> RhetResult<u64> {
        self.sync_fast_tlb();
        let mut executed = 0u64;
        let mut next_irq_check = 0u64;
        let mut pending_steps = 0u64;
        let mut pending_minstret = 0u64;
        let mut jit = match self.jit.take() {
            Some(jit) => jit,
            None => return Ok(0),
        };
        let mut fregs = self.fregs;
        let mut state = self.new_jit_state(&mut fregs);
        self.jit_fault = None;
        let read_tlb = self.read_fast_tlb.as_ptr() as *mut std::ffi::c_void;
        let write_tlb = self.write_fast_tlb.as_ptr() as *mut std::ffi::c_void;
        // SAFETY: `self` outlives this batch; the engine was moved out of the
        // CPU and helpers/fetch dereference `self_ptr` one call at a time.
        let self_ptr = self as *mut RiscvCpu as *mut u8;
        let mut helper_ctx = HelperContext::new(self_ptr, Self::jit_load, Self::jit_store);
        helper_ctx.read_tlb = read_tlb;
        helper_ctx.write_tlb = write_tlb;
        helper_ctx.cbo_zero_fn = Self::jit_cbo_zero;
        let trace_enabled = tracing::enabled!(target: trace_cat::JIT, tracing::Level::TRACE);
        let chain_mode = jit.chain_enabled() && budget_ns >= MAX_TB_INSNS && !trace_enabled;
        if jit.chain_enabled() {
            helper_ctx.chain_slots = jit.chain_slot_ptr();
            helper_ctx.chain_generation = if chain_mode {
                jit.chain_generation()
            } else {
                0
            };
            helper_ctx.chain_steps = u64::MAX / 2;
            helper_ctx.chain_irq_steps = u64::MAX / 2;
        }
        let mut pending_patch: Option<(u64, u64, usize)> = None;
        let fetch_fn = |pc: u64| -> Result<u64, (u64, u64)> {
            // SAFETY: called synchronously by translate while the engine is a
            // local variable and no other CPU reference is live.
            let cpu = unsafe { &mut *(self_ptr as *mut RiscvCpu) };
            let pa = match cpu.translate(pc, mmu::AccessType::Fetch, 2) {
                Ok(pa) => pa,
                Err(fault) => return Err((fault.cause, fault.tval)),
            };
            let lo = match cpu.phys_read_checked(pa, 2) {
                Ok(value) => value as u16,
                Err(_) => return Err((1, pc)),
            };
            if lo & 0x3 != 0x3 {
                Ok(lo as u64)
            } else {
                let hi_pa = if pc & 0xfff == 0xffe {
                    match cpu.translate(pc.wrapping_add(2), mmu::AccessType::Fetch, 2) {
                        Ok(hi_pa) => hi_pa,
                        Err(fault) => return Err((fault.cause, fault.tval)),
                    }
                } else {
                    pa.checked_add(2).ok_or((1, pc))?
                };
                let mode = cpu.effective_priv(mmu::AccessType::Fetch);
                if !pmp::check(&cpu.csr, mode, pa, 2, mmu::AccessType::Fetch)
                    || !pmp::check(&cpu.csr, mode, hi_pa, 2, mmu::AccessType::Fetch)
                {
                    return Err((1, pc));
                }
                let hi = match cpu.phys_read_checked(hi_pa, 2) {
                    Ok(value) => value as u16,
                    Err(_) => return Err((1, pc)),
                };
                Ok(((hi as u64) << 16) | lo as u64)
            }
        };

        while executed < budget_ns && !self.halted {
            if executed >= next_irq_check {
                self.csr
                    .advance_counters_split(pending_steps, pending_minstret);
                pending_steps = 0;
                pending_minstret = 0;
                self.jit = Some(jit);
                self.maybe_invalidate_remote_code();
                self.check_interrupt();
                jit = match self.jit.take() {
                    Some(jit) => jit,
                    None => return Ok(executed),
                };
                if self.halted {
                    break;
                }
                next_irq_check = executed + 1024;
                // check_interrupt may have delivered a trap (pc/priv/mstatus).
                state.pc = self.pc;
                state.fs = self.csr.mstatus & csr::MSTATUS_FS_MASK;
                state.reservation_active = u64::from(self.arch.reservation.is_some());
            }

            if chain_mode {
                self.wfi_pulse = false;
                let remaining = budget_ns.saturating_sub(executed).max(1);
                let resolve_pc = state.pc;
                let resolved =
                    jit.resolve_block(resolve_pc, self.priv_mode, self.csr.satp, &fetch_fn);
                if let Some((gen, patch_pc, slot)) = pending_patch.take() {
                    if gen == jit.chain_generation() && patch_pc == resolve_pc {
                        if let Ok(block) = &resolved {
                            jit.patch_chain_slot(
                                slot,
                                block.code as u64,
                                block.insn_count,
                                resolve_pc,
                            );
                        }
                    }
                }
                let block = match resolved {
                    Ok(block) => block,
                    Err(_) => {
                        self.csr
                            .advance_counters_split(pending_steps, pending_minstret);
                        pending_steps = 0;
                        pending_minstret = 0;
                        self.commit_jit_registers(&state, fregs);
                        // Batch consecutive Deferred (cold/fallback) instructions
                        // while keeping the CPU state authoritative. Each step
                        // still resolves its PC so tiering/hotness semantics are
                        // unchanged; state commit/restore and JIT engine moves
                        // happen once per batch.
                        let mut jit_opt = Some(jit);
                        loop {
                            let pc_now = self.pc;
                            let ready = match jit_opt.as_mut() {
                                Some(engine) => engine
                                    .resolve_block(pc_now, self.priv_mode, self.csr.satp, &fetch_fn)
                                    .is_ok(),
                                None => break,
                            };
                            if ready {
                                break;
                            }
                            let before_step = self.insn_count;
                            self.step_one_interp_with_jit(&mut jit_opt);
                            let ran_step = self.insn_count - before_step;
                            let minstret_ran = if self.suppress_instret {
                                self.suppress_instret = false;
                                ran_step.saturating_sub(1)
                            } else {
                                ran_step
                            };
                            self.csr.advance_counters_split(ran_step, minstret_ran);
                            executed += ran_step.max(1);
                            if self.wfi_pulse || self.halted {
                                break;
                            }
                            if self.irq_check_pending {
                                self.irq_check_pending = false;
                                next_irq_check = executed;
                                break;
                            }
                            if executed >= next_irq_check || executed >= budget_ns {
                                break;
                            }
                        }
                        jit = match jit_opt.take() {
                            Some(jit) => jit,
                            None => return Ok(executed),
                        };
                        state = self.new_jit_state(&mut fregs);
                        self.jit_fault = None;
                        if self.wfi_pulse {
                            break;
                        }
                        continue;
                    }
                };
                if block.insn_count > remaining {
                    // Slice boundary: end at this TB boundary; the next slice
                    // starts with a full budget at the same PC.
                    break;
                }
                state.reservation_active = u64::from(self.arch.reservation.is_some());
                self.jit_fault = None;
                let run_gen = jit.chain_generation();
                helper_ctx.chain_slots = jit.chain_slot_ptr();
                helper_ctx.chain_generation = run_gen;
                helper_ctx.chain_steps = remaining;
                helper_ctx.chain_irq_steps = next_irq_check.saturating_sub(executed).max(1);
                helper_ctx.chain_next_entry = 0;
                helper_ctx.chain_miss_slot = 0;
                helper_ctx.chain_miss_pc = 0;
                let entry = block.code as u64;
                // SAFETY: `block.code` was produced by this engine's host
                // backend for the exact `JitCpuState`/`HelperContext` layout;
                // both references stay live and exclusive during the run.
                let tb_count = unsafe { run_jit_chain(entry, &mut state, &mut helper_ctx) };
                jit.add_executions(tb_count);
                jit.record_chain_run(tb_count);
                let chain_retired = remaining.saturating_sub(helper_ctx.chain_steps);
                if state.exit_reason == EXIT_BLOCK_END {
                    let miss_slot = helper_ctx.chain_miss_slot;
                    if miss_slot != 0 {
                        jit.record_chain_miss();
                        pending_patch =
                            Some((run_gen, helper_ctx.chain_miss_pc, (miss_slot - 1) as usize));
                    }
                    state.insn_count = 0;
                    self.pc = state.pc;
                    self.insn_count += chain_retired;
                    let minstret_ran = if self.suppress_instret {
                        self.suppress_instret = false;
                        chain_retired.saturating_sub(1)
                    } else {
                        chain_retired
                    };
                    pending_steps += chain_retired;
                    pending_minstret += minstret_ran;
                    if state.fp_dirty != 0 {
                        self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
                        fp_math::reset_host();
                        state.fp_dirty = 0;
                    }
                    executed += chain_retired.max(1);
                    if self.irq_check_pending {
                        self.irq_check_pending = false;
                        next_irq_check = executed;
                    }
                    continue;
                }
                pending_patch = None;
                if chain_retired > 0 {
                    self.insn_count += chain_retired;
                    pending_steps += chain_retired;
                    pending_minstret += chain_retired;
                    executed += chain_retired;
                }
                self.csr
                    .advance_counters_split(pending_steps, pending_minstret);
                pending_steps = 0;
                pending_minstret = 0;
                let before = self.insn_count;
                self.jit = Some(jit);
                self.apply_jit_exit(&state, fregs);
                jit = match self.jit.take() {
                    Some(jit) => jit,
                    None => return Ok(executed),
                };
                let ran = self.insn_count - before;
                let minstret_ran = if self.suppress_instret {
                    self.suppress_instret = false;
                    ran.saturating_sub(1)
                } else {
                    ran
                };
                self.csr.advance_counters_split(ran, minstret_ran);
                executed += ran.max(1);
                if self.irq_check_pending {
                    self.irq_check_pending = false;
                    next_irq_check = executed;
                }
                state = self.new_jit_state(&mut fregs);
                self.jit_fault = None;
                if self.wfi_pulse || self.halted {
                    break;
                }
                continue;
            }

            let before = self.insn_count;
            let enter_pc = state.pc;
            let enter_priv = self.priv_mode;
            self.wfi_pulse = false;
            let remaining = budget_ns.saturating_sub(executed).max(1);
            state.reservation_active = u64::from(self.arch.reservation.is_some());
            self.jit_fault = None;
            let outcome = jit.execute_bounded_outcome(
                &mut state,
                &mut helper_ctx,
                self.priv_mode,
                self.csr.satp,
                &fetch_fn,
                remaining,
            );
            if outcome == rhetsim_tcg::engine::BoundedOutcome::TooLarge
                && executed > 0
                && budget_ns >= MAX_TB_INSNS
            {
                // Slice budget: end at this TB boundary. The next slice starts
                // with a full budget at the same PC instead of interpreting the
                // tail of a hot block one instruction at a time. Tiny budgets
                // (single-step/debug callers) keep exact consumption below.
                break;
            }
            if outcome != rhetsim_tcg::engine::BoundedOutcome::Executed {
                self.csr
                    .advance_counters_split(pending_steps, pending_minstret);
                pending_steps = 0;
                pending_minstret = 0;
                // Commit batched register state before the interpreter step.
                self.commit_jit_registers(&state, fregs);
                // Restore the engine so an interpreted FENCE.I / CSR can
                // invalidate or reconfigure the cached blocks.
                self.jit = Some(jit);
                self.step_one_interp();
                jit = match self.jit.take() {
                    Some(jit) => jit,
                    None => return Ok(executed),
                };
                let ran = self.insn_count - before;
                let minstret_ran = if self.suppress_instret {
                    self.suppress_instret = false;
                    ran.saturating_sub(1)
                } else {
                    ran
                };
                self.csr.advance_counters_split(ran, minstret_ran);
                executed += ran.max(1);
                if self.irq_check_pending {
                    self.irq_check_pending = false;
                    next_irq_check = executed;
                }
                state = self.new_jit_state(&mut fregs);
                self.jit_fault = None;
                if self.wfi_pulse {
                    break;
                }
                continue;
            }

            let ran_tb = state.insn_count;
            if state.exit_reason == EXIT_BLOCK_END {
                state.insn_count = 0;
                self.pc = state.pc;
                self.insn_count += ran_tb;
                let minstret_ran = if self.suppress_instret {
                    self.suppress_instret = false;
                    ran_tb.saturating_sub(1)
                } else {
                    ran_tb
                };
                pending_steps += ran_tb;
                pending_minstret += minstret_ran;
                if state.fp_dirty != 0 {
                    self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
                    fp_math::reset_host();
                    state.fp_dirty = 0;
                }
                tracing::trace!(
                    target: trace_cat::JIT,
                    hart = self.csr.mhartid,
                    pc = format_args!("0x{:08X}", enter_pc),
                    priv = %priv_name(enter_priv),
                    insns = ran_tb,
                    next_pc = format_args!("0x{:08X}", state.pc),
                    "block"
                );
                executed += ran_tb.max(1);
                if self.irq_check_pending {
                    self.irq_check_pending = false;
                    next_irq_check = executed;
                }
                continue;
            }

            self.csr
                .advance_counters_split(pending_steps, pending_minstret);
            pending_steps = 0;
            pending_minstret = 0;
            // Non-block-end exit: run the existing architectural exit handler
            // with the engine restored so code invalidation/fence paths work.
            self.jit = Some(jit);
            self.apply_jit_exit(&state, fregs);
            jit = match self.jit.take() {
                Some(jit) => jit,
                None => return Ok(executed),
            };
            let ran = self.insn_count - before;
            let minstret_ran = if self.suppress_instret {
                self.suppress_instret = false;
                ran.saturating_sub(1)
            } else {
                ran
            };
            self.csr.advance_counters_split(ran, minstret_ran);
            tracing::trace!(
                target: trace_cat::JIT,
                hart = self.csr.mhartid,
                pc = format_args!("0x{:08X}", enter_pc),
                priv = %priv_name(enter_priv),
                insns = ran,
                next_pc = format_args!("0x{:08X}", self.pc),
                "block"
            );
            executed += ran.max(1);
            if self.irq_check_pending {
                self.irq_check_pending = false;
                next_irq_check = executed;
            }
            state = self.new_jit_state(&mut fregs);
            self.jit_fault = None;
            if self.wfi_pulse || self.halted {
                break;
            }
        }

        self.csr
            .advance_counters_split(pending_steps, pending_minstret);
        // Persist batched register/FP state accumulated since the last sync.
        if state.fp_dirty != 0 {
            self.csr.mstatus |= csr::MSTATUS_FS_DIRTY;
            fp_math::reset_host();
        }
        self.fregs = fregs;
        self.csr.fcsr = state.fcsr as u32;
        self.regs = state.regs;
        self.regs[0] = 0;
        self.jit = Some(jit);
        Ok(executed)
    }
}

/// Tight trampoline for chained translation blocks: call the current entry,
/// follow `chain_next_entry` until a block returns to the runtime.
///
/// # Safety
///
/// Every entry pointer must have been produced by the host backend for the
/// exact `JitCpuState`/`HelperContext` layouts and stay live and exclusive.
#[inline(never)]
unsafe fn run_jit_chain(entry: u64, state: &mut JitCpuState, ctx: &mut HelperContext) -> u64 {
    let state_ptr: *mut JitCpuState = state;
    let ctx_ptr: *mut HelperContext = ctx;
    let mut code = entry;
    let mut tb_count = 0u64;
    loop {
        // SAFETY: caller guarantees the entry is executable compiled code
        // with the `(state, ctx)` ABI.
        let func: unsafe extern "C" fn(*mut JitCpuState, *mut HelperContext) =
            unsafe { std::mem::transmute::<usize, _>(code as usize) };
        tb_count += 1;
        // SAFETY: both pointers are live and exclusively borrowed.
        unsafe {
            func(state_ptr, ctx_ptr);
        }
        let next = unsafe { (*ctx_ptr).chain_next_entry };
        if next == 0 {
            return tb_count;
        }
        code = next;
    }
}

impl ExecutionBackend for RiscvCpu {
    fn exec(&mut self, budget_ns: u64) -> RhetResult<u64> {
        if self.jit.as_ref().is_some_and(|jit| jit.is_v2()) {
            return self.exec_jit_v2(budget_ns);
        }
        self.sync_fast_tlb();
        let mut executed = 0u64;
        // Irq-line syncing is not free; a block only runs a handful of
        // instructions, so poll every 1024 instructions instead of per block.
        let mut next_irq_check = 0u64;
        while executed < budget_ns && !self.halted {
            if executed >= next_irq_check {
                self.maybe_invalidate_remote_code();
                self.check_interrupt();
                if self.halted {
                    break;
                }
                next_irq_check = executed + 1024;
            }

            let before = self.insn_count;
            let enter_pc = self.pc;
            let enter_priv = self.priv_mode;
            self.wfi_pulse = false;
            let remaining = budget_ns.saturating_sub(executed).max(1);
            let used_jit = self.jit_step(remaining);
            if !used_jit {
                self.step_one_interp();
            }
            let ran = self.insn_count - before;
            // A write to minstret suppresses that instruction's own increment.
            let minstret_ran = if self.suppress_instret {
                self.suppress_instret = false;
                ran.saturating_sub(1)
            } else {
                ran
            };
            self.csr.advance_counters_split(ran, minstret_ran);
            if used_jit {
                tracing::trace!(
                    target: trace_cat::JIT,
                    hart = self.csr.mhartid,
                    pc = format_args!("0x{:08X}", enter_pc),
                    priv = %priv_name(enter_priv),
                    insns = ran,
                    next_pc = format_args!("0x{:08X}", self.pc),
                    "block"
                );
            }
            executed += ran.max(1);
            if self.irq_check_pending {
                self.irq_check_pending = false;
                next_irq_check = executed;
            }
            // Stop at the WFI boundary: the guest must not execute past WFI
            // (and disable interrupts again) before the wake event is taken.
            if self.wfi_pulse {
                break;
            }
        }
        Ok(executed)
    }

    fn reset(&mut self) -> RhetResult<()> {
        Unit::reset(self)
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn resume(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn save_state(&self) -> RhetResult<Vec<u8>> {
        Ok(self.save_snapshot_data())
    }

    fn load_state(&mut self, data: &[u8]) -> RhetResult<()> {
        if data.starts_with(crate::cpu::snapshot::SNAPSHOT_MAGIC) {
            return self.load_snapshot_data(data);
        }
        self.load_legacy_state(data)
    }

    fn backend_name(&self) -> &'static str {
        let jit = self.jit.is_some();
        match (self.cpu_type, jit) {
            (crate::isa::profile::RiscvCpuType::Virt, true) => "rv64-virt-jit",
            (crate::isa::profile::RiscvCpuType::Virt, false) => "rv64-virt-interp",
            (crate::isa::profile::RiscvCpuType::U74, true) => "rv64-u74-jit",
            (crate::isa::profile::RiscvCpuType::U74, false) => "rv64-u74-interp",
            (crate::isa::profile::RiscvCpuType::C908, true) => "rv64-c908-jit",
            (crate::isa::profile::RiscvCpuType::C908, false) => "rv64-c908-interp",
            (crate::isa::profile::RiscvCpuType::C908V, true) => "rv64-c908v-jit",
            (crate::isa::profile::RiscvCpuType::C908V, false) => "rv64-c908v-interp",
            (crate::isa::profile::RiscvCpuType::RhetSimRv64Ima, true) => "rv64ima-jit",
            (crate::isa::profile::RiscvCpuType::RhetSimRv64Ima, false) => "rv64ima-interp",
        }
    }
}
