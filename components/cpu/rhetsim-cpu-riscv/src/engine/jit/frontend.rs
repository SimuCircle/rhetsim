//! RISC-V JIT frontend and block compiler.

use cranelift_codegen::ir::types::I64;
use cranelift_codegen::ir::InstBuilder;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

use crate::isa::bitmanip::{bitmanip_imm_requirements, bitmanip_reg_requirements};
use crate::isa::csr::MISA_EXT_MASK;
use crate::isa::decode::{decode, decode_compressed, Instruction};
use crate::isa::profile::{IsaExtensions, RiscvCpuType};
use rhetsim_tcg::engine::TcgEngine;
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::TcgHostBackend;
use rhetsim_tcg::host_backends::{native_backend, NativeHostBackend};
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};
use rhetsim_tcg::runtime::{begin_block, block_function, execute_block, memflags};
use std::ops::{Deref, DerefMut};

use super::emit::{emit_exit_with_pc, emit_instruction, EmitCtx, EmitInsn};
use super::helpers::helper_symbols;
use super::state::{tb_cache_index, JitCpuState, TbKey, EXIT_BLOCK_END, STATE_FREGS};
use super::HelperContext;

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
    fb_ctx: FunctionBuilderContext,
    tb_counter: u64,
}

impl RiscvFrontend {
    pub fn new(cpu_type: RiscvCpuType) -> Self {
        let profile = cpu_type.profile();
        Self {
            compressed: cpu_type.has_compressed(),
            extensions: profile.misa() & MISA_EXT_MASK,
            has_zicbom: cpu_type.has_zicbom(),
            has_zicboz: cpu_type.has_zicboz(),
            bitmanip_implemented: profile.implemented,
            profile_has_b: profile.misa() & (1 << 1) != 0,
            smp: false,
            fb_ctx: FunctionBuilderContext::new(),
            tb_counter: 0,
        }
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
        let max_insns = 128;

        while let Ok(raw) = fetch_fn(pc) {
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
                    | Instruction::Amo { .. }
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

            insns.push((insn, pc, size, raw as u32));
            pc = pc.wrapping_add(size);

            if is_block_end || insns.len() >= max_insns {
                break;
            }
        }

        if insns.is_empty() {
            return None;
        }

        let end_pc = pc;
        let insn_count = insns.len() as u64;

        self.tb_counter += 1;
        let func_name = format!("tb_{}", self.tb_counter);

        let mut func = block_function(&func_name, backend);

        let load_ref = backend.declare_helper(&mut func, "helper_load");
        let store_ref = backend.declare_helper(&mut func, "helper_store");
        let cbo_zero_ref = backend.declare_helper(&mut func, "helper_cbo_zero");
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
                clmul_refs,
                fp_begin_ref,
                fp_end_ref,
                fcvt_to_int_ref,
                fcvt_from_int_ref,
                fcvt_fmt_ref,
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

            // Fallthrough: set PC past end of block
            emit_exit_with_pc(
                &mut builder,
                state_ptr,
                end_pc,
                EXIT_BLOCK_END,
                insn_count as usize,
            );
            builder.ins().jump(exit_block, &[]);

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
}

/// Facade preserved for the CPU component.
pub struct JitEngine {
    engine: TcgEngine<RiscvFrontend, NativeHostBackend>,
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
        let backend = native_backend(&helper_symbols());
        let frontend = RiscvFrontend::new(cpu_type);
        Self {
            engine: TcgEngine::new(frontend, backend),
        }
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
        let key = TbKey::new(state.pc, priv_mode, satp);
        self.engine
            .execute_bounded(state, helper_ctx, key, fetch_fn, max_insns)
    }
}
