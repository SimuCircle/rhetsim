//! RISC-V JIT frontend and block compiler.

use cranelift_codegen::ir::types::I64;
use cranelift_codegen::ir::InstBuilder;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

use crate::isa::bitmanip::{bitmanip_imm_requirements, bitmanip_reg_requirements};
use crate::isa::csr::MISA_EXT_MASK;
use crate::isa::decode::{decode, decode_compressed, Instruction};
use crate::isa::profile::{IsaExtensions, RiscvCpuType};
use rhetsim_tcg::engine::TcgEngine;
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::TcgHostBackend;
use rhetsim_tcg::host_backends::{native_backend, NativeHostBackend};
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};
use rhetsim_tcg::runtime::{
    begin_block, block_function, execute_block, memflags, ChainSlot, CHAIN_INDIRECT_SLOTS,
};
use std::ops::{Deref, DerefMut};

use super::emit::{
    emit_chain_exit_with_pc, emit_exit_with_pc, emit_instruction, EmitCtx, EmitInsn, RegVars,
};
use super::helpers::helper_symbols;

/// Maximum number of guest instructions in one translated block.
pub(crate) const MAX_TB_INSNS: u64 = 128;
use super::state::{tb_cache_index, JitCpuState, TbKey, EXIT_BLOCK_END, STATE_FREGS};
use super::HelperContext;

/// Conservative GPR read/write masks for one decoded instruction.
/// FP register fields that share encoding positions with GPRs (mixed FP
/// opcodes) are conservatively treated as touched; x0 is never tracked.
fn insn_reg_masks(insn: &Instruction) -> (u32, u32) {
    fn mark(mask: &mut u32, reg: u8) {
        if reg != 0 {
            *mask |= 1u32 << reg;
        }
    }
    let mut reads = 0u32;
    let mut writes = 0u32;
    match insn {
        Instruction::Lui { rd, .. }
        | Instruction::Auipc { rd, .. }
        | Instruction::Jal { rd, .. } => mark(&mut writes, *rd),
        Instruction::Jalr { rd, rs1, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
        }
        Instruction::Branch { rs1, rs2, .. } => {
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::Load { rd, rs1, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
        }
        Instruction::Store { rs1, rs2, .. } => {
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::FpLoad { rs1, .. } => mark(&mut reads, *rs1),
        Instruction::FpStore { rs1, .. } => mark(&mut reads, *rs1),
        Instruction::FpOp { rd, rs1, rs2, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::FpFma { .. } => {}
        Instruction::Bitmanip { rd, rs1, rs2, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::BitmanipImm { rd, rs1, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
        }
        Instruction::OpImm { rd, rs1, .. } | Instruction::OpImm32 { rd, rs1, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
        }
        Instruction::Op { rd, rs1, rs2, .. } | Instruction::Op32 { rd, rs1, rs2, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::Csr { rd, rs1, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
        }
        Instruction::Amo { rd, rs1, rs2, .. } => {
            mark(&mut writes, *rd);
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::SfenceVma { rs1, rs2 } => {
            mark(&mut reads, *rs1);
            mark(&mut reads, *rs2);
        }
        Instruction::Cbo { rs1, .. } => mark(&mut reads, *rs1),
        Instruction::Ecall
        | Instruction::Ebreak
        | Instruction::Mret
        | Instruction::Sret
        | Instruction::Wfi
        | Instruction::Fence
        | Instruction::FenceI
        | Instruction::TheadSync
        | Instruction::Thead { .. }
        | Instruction::Vector { .. }
        | Instruction::Unknown(_) => {}
    }
    (reads, writes)
}

/// RISC-V frontend: decode, lower to Cranelift IR, and run compiled blocks.
pub struct RiscvFrontend {
    compressed: bool,
    /// Current `misa` extension bits, updated after guest MISA writes.
    extensions: u64,
    has_zicbom: bool,
    has_zicboz: bool,
    bitmanip_implemented: IsaExtensions,
    profile_has_b: bool,
    /// MTTCG mode: guest FENCE becomes a block exit so the interpreter emits
    /// a host store/load barrier.
    smp: bool,
    /// JIT V2: keep guest GPRs in Cranelift variables (host registers) inside
    /// a translation block and flush only written registers on exit.
    v2: bool,
    /// JIT V2.2 chaining: emit validated chain exits and expose a stable
    /// chain-slot table for runtime patching.
    chain_enabled: bool,
    chain_generation: u64,
    chain_slots: Vec<ChainSlot>,
    next_chain_slot: usize,
    fb_ctx: FunctionBuilderContext,
    tb_counter: u64,
}

impl RiscvFrontend {
    pub fn new(cpu_type: RiscvCpuType) -> Self {
        Self::new_for_version(cpu_type, false)
    }

    pub fn new_for_version(cpu_type: RiscvCpuType, v2: bool) -> Self {
        let profile = cpu_type.profile();
        let chain_requested = std::env::var_os("RHETSIM_TB_CHAIN").is_none_or(|value| {
            let text = value.to_string_lossy();
            !text.is_empty() && text != "0" && !text.eq_ignore_ascii_case("false")
        });
        Self {
            compressed: cpu_type.has_compressed(),
            extensions: profile.misa() & MISA_EXT_MASK,
            has_zicbom: cpu_type.has_zicbom(),
            has_zicboz: cpu_type.has_zicboz(),
            bitmanip_implemented: profile.implemented,
            profile_has_b: profile.misa() & (1 << 1) != 0,
            smp: false,
            v2,
            chain_enabled: v2 && chain_requested,
            chain_generation: 1,
            chain_slots: Vec::new(),
            next_chain_slot: 0,
            fb_ctx: FunctionBuilderContext::new(),
            tb_counter: 0,
        }
    }

    pub(crate) fn chain_enabled(&self) -> bool {
        self.chain_enabled
    }

    pub(crate) fn chain_generation(&self) -> u64 {
        self.chain_generation
    }

    pub(crate) fn alloc_chain_slots(&mut self, count: usize) -> usize {
        let base = self.next_chain_slot;
        self.next_chain_slot += count;
        if self.chain_slots.len() < self.next_chain_slot {
            self.chain_slots
                .resize(self.next_chain_slot, ChainSlot::default());
        }
        base
    }

    pub(crate) fn chain_slot_ptr(&mut self) -> *mut u8 {
        self.chain_slots.as_mut_ptr() as *mut u8
    }

    pub(crate) fn patch_chain_slot(
        &mut self,
        slot: usize,
        entry: u64,
        insn_count: u64,
        target_pc: u64,
    ) {
        if let Some(entry_ref) = self.chain_slots.get_mut(slot) {
            entry_ref.entry = entry;
            entry_ref.generation = self.chain_generation;
            entry_ref.insn_count = insn_count;
            entry_ref.target_pc = target_pc;
        }
    }

    fn reset_chain_table(&mut self) {
        self.chain_generation = self.chain_generation.wrapping_add(1).max(1);
        self.chain_slots.clear();
        self.next_chain_slot = 0;
    }

    /// Invalidate every chain slot while keeping slot allocations for
    /// surviving blocks (ranged invalidation).
    fn bump_chain_generation(&mut self) {
        self.chain_generation = self.chain_generation.wrapping_add(1).max(1);
    }

    /// Whether the last instruction of a block unconditionally terminates it
    /// (the emitter has already jumped to the exit block). Used by V2 to
    /// terminate the unreachable continuation block without touching
    /// Cranelift variables that are not defined there.
    fn ends_in_unconditional_exit(insn: &Instruction, smp: bool) -> bool {
        matches!(
            insn,
            Instruction::Jal { .. }
                | Instruction::Jalr { .. }
                | Instruction::Branch { .. }
                | Instruction::Ecall
                | Instruction::Ebreak
                | Instruction::Mret
                | Instruction::Sret
                | Instruction::Wfi
                | Instruction::SfenceVma { .. }
                | Instruction::Csr { .. }
                | Instruction::FenceI
                | Instruction::Unknown(_)
        ) || (smp && matches!(insn, Instruction::Fence))
    }

    /// Update the extension view after a guest MISA write.
    pub fn set_misa_extensions(&mut self, misa: u64) {
        let extensions = misa & MISA_EXT_MASK;
        self.extensions = extensions;
        self.compressed = extensions & (1 << 2) != 0;
    }

    fn has_ext(&self, bit: u32) -> bool {
        self.extensions & (1u64 << bit) != 0
    }

    fn has_fp(&self) -> bool {
        self.has_ext(5)
    }

    fn has_double(&self) -> bool {
        self.has_ext(3)
    }

    fn bitmanip_supported(&self, requirements: &[IsaExtensions]) -> bool {
        if !requirements
            .iter()
            .any(|extension| self.bitmanip_implemented.contains(*extension))
        {
            return false;
        }
        let part_of_b = requirements.iter().any(|ext| {
            matches!(
                *ext,
                IsaExtensions::ZBA | IsaExtensions::ZBB | IsaExtensions::ZBS
            )
        });
        !(part_of_b && self.profile_has_b && !self.has_ext(1))
    }

    fn instruction_supported(&self, insn: &Instruction) -> bool {
        match insn {
            Instruction::Op { funct7, .. } | Instruction::Op32 { funct7, .. }
                if *funct7 == 0x01 =>
            {
                self.has_ext(12)
            }
            Instruction::Amo { .. } => self.has_ext(0),
            Instruction::FpLoad { width, .. } | Instruction::FpStore { width, .. } => {
                if *width == 8 {
                    self.has_double()
                } else {
                    self.has_fp()
                }
            }
            Instruction::FpOp { funct7, .. } => {
                if funct7 & 1 != 0 || *funct7 == 0x20 {
                    self.has_double()
                } else {
                    self.has_fp()
                }
            }
            Instruction::FpFma { funct7, .. } => {
                if funct7 & 1 != 0 {
                    self.has_double()
                } else {
                    self.has_fp()
                }
            }
            Instruction::Cbo { op, .. } => match *op {
                0..=2 => self.has_zicbom,
                4 => self.has_zicboz,
                // Reserved op: let the JIT emitter take the same trap path as
                // the interpreter instead of forcing a fallback.
                _ => true,
            },
            // IALIGN=32 control-flow targets must raise the misaligned-fetch
            // exception before linking or writing the PC; let the interpreter
            // own those blocks while C is disabled.
            Instruction::Jal { .. } | Instruction::Jalr { .. } | Instruction::Branch { .. }
                if !self.compressed =>
            {
                false
            }
            Instruction::Bitmanip {
                opcode,
                funct7,
                funct3,
                ..
            } => match bitmanip_reg_requirements(*opcode, *funct7, *funct3) {
                Some(requirements) => self.bitmanip_supported(requirements),
                None => true,
            },
            Instruction::BitmanipImm {
                opcode,
                funct3,
                funct12,
                ..
            } => match bitmanip_imm_requirements(*opcode, *funct3, *funct12) {
                Some(requirements) => self.bitmanip_supported(requirements),
                None => true,
            },
            // th.sync requires a host memory barrier; let the interpreter own
            // blocks containing it rather than emitting a no-op.
            Instruction::TheadSync => false,
            Instruction::Thead { .. } => false,
            _ => true,
        }
    }

    /// Switch FENCE lowering to the MTTCG (host barrier) form.
    pub fn set_mttcg(&mut self, enabled: bool) {
        self.smp = enabled;
    }

    pub fn mttcg(&self) -> bool {
        self.smp
    }

    fn compile_block<B: TcgHostBackend>(
        &mut self,
        backend: &mut B,
        start_pc: u64,
        fetch_fn: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Option<TcgBlock> {
        let mut insns = Vec::new();
        let mut pc = start_pc;
        let max_insns = MAX_TB_INSNS as usize;

        while let Ok(raw) = fetch_fn(pc) {
            // Keep each translated block within one 4 KiB guest page unless
            // the first instruction itself straddles the boundary. This lets
            // SFENCE.VMA invalidate translated code per translation granule.
            if !insns.is_empty() && (pc & 0xfff) == 0 {
                break;
            }
            let half = raw as u16;
            if half == 0 {
                break;
            }

            let (insn, size) = if half & 0x3 != 0x3 {
                if !self.compressed {
                    return None;
                }
                (decode_compressed(half), 2u64)
            } else {
                (decode(raw as u32), 4u64)
            };

            if matches!(insn, Instruction::Vector { .. }) || !self.instruction_supported(&insn) {
                return None;
            }

            let is_block_end = matches!(
                insn,
                Instruction::Jal { .. }
                    | Instruction::Jalr { .. }
                    | Instruction::Branch { .. }
                    | Instruction::Ecall
                    | Instruction::Ebreak
                    | Instruction::Mret
                    | Instruction::Sret
                    | Instruction::Wfi
                    | Instruction::Csr { .. }
                    | Instruction::SfenceVma { .. }
                    | Instruction::FenceI
                    | Instruction::Unknown(_)
            ) || (self.smp && matches!(insn, Instruction::Fence));

            // Start a fresh block at every CSR instruction: it is executed by
            // the interpreter after the block exits, and counter reads after
            // a minstret write must not observe pre-CSR increments applied
            // late.
            if matches!(insn, Instruction::Csr { .. }) && !insns.is_empty() {
                break;
            }

            let crosses_page = (pc & !0xfff) != (pc.wrapping_add(size).wrapping_sub(1) & !0xfff);
            insns.push((insn, pc, size, raw as u32));
            pc = pc.wrapping_add(size);

            if crosses_page || is_block_end || insns.len() >= max_insns {
                break;
            }
        }

        if insns.is_empty() {
            return None;
        }

        let end_pc = pc;
        let insn_count = insns.len() as u64;

        let has_fp = insns.iter().any(|(insn, ..)| {
            matches!(
                insn,
                Instruction::FpLoad { .. }
                    | Instruction::FpStore { .. }
                    | Instruction::FpOp { .. }
                    | Instruction::FpFma { .. }
            )
        });
        let chain_slot_base = if self.chain_enabled && !has_fp {
            let slot_count = match insns.last().map(|(insn, ..)| insn) {
                Some(Instruction::Jalr { .. }) => CHAIN_INDIRECT_SLOTS as usize,
                Some(Instruction::Branch { .. }) => 2,
                _ => 1,
            };
            Some(self.alloc_chain_slots(slot_count) as u32)
        } else {
            None
        };

        self.tb_counter += 1;
        let func_name = format!("tb_{}", self.tb_counter);

        let mut func = block_function(&func_name, backend);

        let load_ref = backend.declare_helper(&mut func, "helper_load");
        let store_ref = backend.declare_helper(&mut func, "helper_store");
        let cbo_zero_ref = backend.declare_helper(&mut func, "helper_cbo_zero");
        let amo_ref = backend.declare_helper(&mut func, "helper_amo");
        let clmul_refs = [
            backend.declare_helper(&mut func, "helper_clmul"),
            backend.declare_helper(&mut func, "helper_clmulh"),
            backend.declare_helper(&mut func, "helper_clmulr"),
        ];
        let fp_begin_ref = backend.declare_helper(&mut func, "helper_fp_begin");
        let fp_end_ref = backend.declare_helper(&mut func, "helper_fp_end");
        let fcvt_to_int_ref = backend.declare_helper(&mut func, "helper_fcvt_to_int");
        let fcvt_from_int_ref = backend.declare_helper(&mut func, "helper_fcvt_from_int");
        let fcvt_fmt_ref = backend.declare_helper(&mut func, "helper_fcvt_fmt");
        let frontend_config = backend.target_config();

        let smp = self.smp;
        {
            let mut builder = FunctionBuilder::new(&mut func, &mut self.fb_ctx);
            let (state_ptr, mem_ctx) = begin_block(&mut builder);

            let read_tlb_base = builder.ins().load(I64, memflags(), mem_ctx, 24);
            let write_tlb_base = builder.ins().load(I64, memflags(), mem_ctx, 32);
            let fregs_base = builder.ins().load(I64, memflags(), state_ptr, STATE_FREGS);

            let exit_block = builder.create_block();

            let reg_vars = if self.v2 {
                let mut touched = 0u32;
                let mut written = 0u32;
                for (insn, ..) in &insns {
                    let (reads, writes) = insn_reg_masks(insn);
                    touched |= reads | writes;
                    written |= writes;
                }
                let vars: [Variable; 32] = std::array::from_fn(|_| builder.declare_var(I64));
                for reg in 1..32u8 {
                    if touched & (1u32 << reg) != 0 {
                        let val = builder
                            .ins()
                            .load(I64, memflags(), state_ptr, (reg as i32) * 8);
                        builder.def_var(vars[reg as usize], val);
                    }
                }
                Some(RegVars {
                    vars,
                    touched: touched & !1u32,
                    written: written & !1u32,
                })
            } else {
                None
            };

            let emit = EmitCtx {
                state_ptr,
                mem_ctx,
                read_tlb_base,
                write_tlb_base,
                fregs_base,
                exit_block,
                load_ref,
                store_ref,
                cbo_zero_ref,
                amo_ref,
                clmul_refs,
                fp_begin_ref,
                fp_end_ref,
                fcvt_to_int_ref,
                fcvt_from_int_ref,
                fcvt_fmt_ref,
                reg_vars,
                chain: self.chain_enabled,
                chain_slot_base,
            };

            for (idx, &(ref insn, insn_pc, insn_size, raw)) in insns.iter().enumerate() {
                emit_instruction(
                    &mut builder,
                    &emit,
                    EmitInsn {
                        insn,
                        insn_pc,
                        insn_size,
                        idx,
                        raw,
                        smp,
                    },
                )?;
            }

            // Fallthrough: set PC past end of block. In V2 a block whose last
            // instruction already emitted an unconditional exit ends in an
            // unreachable continuation block; terminate it without touching
            // variables (they have no dominating definition there).
            let last_is_exit = self.v2
                && insns
                    .last()
                    .is_some_and(|(insn, ..)| Self::ends_in_unconditional_exit(insn, smp));
            if last_is_exit {
                builder.ins().return_(&[]);
            } else if let Some(base) = emit.chain_slot_base {
                emit_chain_exit_with_pc(&mut builder, &emit, end_pc, insn_count as usize, base);
            } else {
                emit_exit_with_pc(
                    &mut builder,
                    &emit,
                    end_pc,
                    EXIT_BLOCK_END,
                    insn_count as usize,
                );
                builder.ins().jump(exit_block, &[]);
            }

            builder.switch_to_block(exit_block);
            builder.seal_block(exit_block);
            builder.ins().return_(&[]);

            builder.finalize(frontend_config);
        }

        Some(TcgBlock {
            function: func,
            guest_pc: start_pc,
            guest_end_pc: end_pc,
            insn_count,
        })
    }
}

impl TcgFrontend for RiscvFrontend {
    type State = JitCpuState;
    type Context = HelperContext;
    type Key = TbKey;

    fn arch_name(&self) -> &'static str {
        "riscv"
    }

    fn cache_index(key: &TbKey) -> usize {
        tb_cache_index(key)
    }

    fn translate<B: TcgHostBackend>(
        &mut self,
        backend: &mut B,
        key: TbKey,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Option<TcgBlock> {
        self.compile_block(backend, key.pc(), fetch)
    }

    fn execute(&self, block: &CompiledBlock, state: &mut JitCpuState, context: &mut HelperContext) {
        state.insn_count = 0;
        // SAFETY: the block was compiled by this frontend's host backend for
        // the `JitCpuState`/`HelperContext` layouts asserted above, and both
        // references stay live and exclusive for the duration of the call.
        unsafe {
            execute_block(block, state, context);
        }
        state.regs[0] = 0;
    }

    fn on_code_invalidated(&mut self) {
        self.reset_chain_table();
    }

    fn key_pc(key: &TbKey) -> u64 {
        key.pc()
    }

    fn on_code_range_invalidated(&mut self) {
        self.bump_chain_generation();
    }
}

/// Facade preserved for the CPU component.
pub struct JitEngine {
    engine: TcgEngine<RiscvFrontend, NativeHostBackend>,
    v2_batch: bool,
    chain_runs: u64,
    chain_tbs: u64,
    chain_misses: u64,
}

impl Deref for JitEngine {
    type Target = TcgEngine<RiscvFrontend, NativeHostBackend>;

    fn deref(&self) -> &Self::Target {
        &self.engine
    }
}

impl DerefMut for JitEngine {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.engine
    }
}

impl Default for JitEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl JitEngine {
    pub fn new() -> Self {
        Self::new_for(RiscvCpuType::default())
    }

    pub fn new_for(cpu_type: RiscvCpuType) -> Self {
        fn env_flag(name: &str) -> Option<bool> {
            std::env::var_os(name).map(|value| {
                let text = value.to_string_lossy();
                !text.is_empty() && text != "0" && !text.eq_ignore_ascii_case("false")
            })
        }
        // JIT V2 is the default engine; RHETSIM_JIT_V2=0 selects the legacy V1
        // path for A/B or fallback runs.
        let v2 = env_flag("RHETSIM_JIT_V2").unwrap_or(true);
        Self::new_for_version(cpu_type, v2)
    }

    pub fn new_for_version(cpu_type: RiscvCpuType, v2: bool) -> Self {
        let backend = native_backend(&helper_symbols());
        let frontend = RiscvFrontend::new_for_version(cpu_type, v2);
        Self {
            engine: TcgEngine::new(frontend, backend),
            v2_batch: v2,
            chain_runs: 0,
            chain_tbs: 0,
            chain_misses: 0,
        }
    }

    pub fn is_v2(&self) -> bool {
        self.v2_batch
    }

    /// Switch FENCE lowering to the MTTCG (host barrier) form. Invalidates
    /// cached blocks because the lowering changes.
    pub fn set_mttcg(&mut self, enabled: bool) {
        if self.engine.frontend().mttcg() == enabled {
            return;
        }
        self.engine.frontend_mut().set_mttcg(enabled);
        self.engine.invalidate_all();
    }

    /// Update the frontend extension view after a guest MISA write.
    pub fn set_misa_extensions(&mut self, misa: u64) {
        self.engine.frontend_mut().set_misa_extensions(misa);
        self.engine.invalidate_all();
    }

    /// Drop cached blocks whose guest PC lies in `[start, end)`.
    pub fn invalidate_pc_range(&mut self, start: u64, end: u64) {
        self.engine.invalidate_pc_range(start, end);
    }

    pub fn execute(
        &mut self,
        state: &mut JitCpuState,
        helper_ctx: &mut HelperContext,
        priv_mode: u8,
        satp: u64,
        fetch_fn: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> bool {
        self.execute_bounded(state, helper_ctx, priv_mode, satp, fetch_fn, u64::MAX)
    }

    /// Execute one block only if its compiled instruction count fits within
    /// `max_insns`; otherwise let the caller interpret the remaining budget.
    pub fn execute_bounded(
        &mut self,
        state: &mut JitCpuState,
        helper_ctx: &mut HelperContext,
        priv_mode: u8,
        satp: u64,
        fetch_fn: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
        max_insns: u64,
    ) -> bool {
        self.execute_bounded_outcome(state, helper_ctx, priv_mode, satp, fetch_fn, max_insns)
            == rhetsim_tcg::engine::BoundedOutcome::Executed
    }

    /// Bounded dispatch returning the reason when no block ran.
    pub fn execute_bounded_outcome(
        &mut self,
        state: &mut JitCpuState,
        helper_ctx: &mut HelperContext,
        priv_mode: u8,
        satp: u64,
        fetch_fn: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
        max_insns: u64,
    ) -> rhetsim_tcg::engine::BoundedOutcome {
        let key = TbKey::new(state.pc, priv_mode, satp);
        match self.engine.resolve_block(key, fetch_fn) {
            Ok(block) => {
                if self.v2_batch && self.engine.frontend().chain_enabled() {
                    // Compilation may have grown the chain-slot table; refresh
                    // the context pointer before generated code runs.
                    helper_ctx.chain_slots = self.engine.frontend_mut().chain_slot_ptr();
                }
                if block.insn_count > max_insns {
                    return rhetsim_tcg::engine::BoundedOutcome::TooLarge;
                }
                self.engine.add_executions(1);
                self.engine.frontend().execute(&block, state, helper_ctx);
                rhetsim_tcg::engine::BoundedOutcome::Executed
            }
            Err(outcome) => outcome,
        }
    }

    /// Resolve a guest PC/context to a compiled block without executing it.
    pub fn resolve_block(
        &mut self,
        pc: u64,
        priv_mode: u8,
        satp: u64,
        fetch_fn: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Result<CompiledBlock, rhetsim_tcg::engine::BoundedOutcome> {
        let key = TbKey::new(pc, priv_mode, satp);
        self.engine.resolve_block(key, fetch_fn)
    }

    pub fn chain_enabled(&self) -> bool {
        self.v2_batch && self.engine.frontend().chain_enabled()
    }

    pub fn chain_generation(&self) -> u64 {
        self.engine.frontend().chain_generation()
    }

    pub fn chain_slot_ptr(&mut self) -> *mut u8 {
        self.engine.frontend_mut().chain_slot_ptr()
    }

    pub fn patch_chain_slot(&mut self, slot: usize, entry: u64, insn_count: u64, target_pc: u64) {
        self.engine
            .frontend_mut()
            .patch_chain_slot(slot, entry, insn_count, target_pc);
    }

    pub fn record_chain_run(&mut self, tbs: u64) {
        self.chain_runs = self.chain_runs.saturating_add(1);
        self.chain_tbs = self.chain_tbs.saturating_add(tbs);
    }

    pub fn record_chain_miss(&mut self) {
        self.chain_misses = self.chain_misses.saturating_add(1);
    }

    /// (chain runs, chained block calls, chain slot misses)
    pub fn chain_stats(&self) -> (u64, u64, u64) {
        (self.chain_runs, self.chain_tbs, self.chain_misses)
    }
}
