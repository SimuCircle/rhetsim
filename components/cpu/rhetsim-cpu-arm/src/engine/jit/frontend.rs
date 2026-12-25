//! AArch64 JIT frontend and block compiler.

use cranelift_codegen::ir::types::I64;
use cranelift_codegen::ir::InstBuilder;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

use crate::isa::decode::decode;
use rhetsim_tcg::engine::TcgEngine;
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::{HelperSymbol, TcgHostBackend};
use rhetsim_tcg::host_backends::{native_backend, NativeHostBackend};
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};
use rhetsim_tcg::runtime::{begin_block, block_function, execute_block};
use std::ops::{Deref, DerefMut};

use super::emit::{emit_exit_const, emit_instruction, EmitCtx};
use super::helpers::{arm_helper_fp, arm_helper_sdiv, arm_helper_udiv};
use super::state::{ArmHelperContext, ArmJitState, EXIT_BLOCK_END, EXIT_FAULT};
use super::support::{is_block_end, is_supported};

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub struct ArmKey {
    pub pc: u64,
}

/// The ARM frontend keeps only per-frontend lowering state; guest state is
/// passed in `ArmJitState`.
pub struct ArmFrontend {
    fb_ctx: FunctionBuilderContext,
}

impl ArmFrontend {
    pub fn new() -> Self {
        Self {
            fb_ctx: FunctionBuilderContext::new(),
        }
    }
}

impl Default for ArmFrontend {
    fn default() -> Self {
        Self::new()
    }
}

impl TcgFrontend for ArmFrontend {
    type State = ArmJitState;
    type Context = ArmHelperContext;
    type Key = ArmKey;

    fn arch_name(&self) -> &'static str {
        "aarch64"
    }

    fn cache_index(key: &ArmKey) -> usize {
        (key.pc >> 2) as usize
    }

    fn translate<B: TcgHostBackend>(
        &mut self,
        backend: &mut B,
        key: ArmKey,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Option<TcgBlock> {
        self.compile_block(backend, key.pc, fetch)
    }

    fn execute(
        &self,
        block: &CompiledBlock,
        state: &mut ArmJitState,
        context: &mut ArmHelperContext,
    ) {
        state.exit_reason = 0;
        state.eret_applied = 0;
        state.exit_pc = state.pc;
        // SAFETY: the block was compiled by this frontend's host backend for
        // the `ArmJitState`/`HelperContext` layouts asserted above, and both
        // references stay live and exclusive for the duration of the call.
        unsafe {
            execute_block(block, state, context);
        }
        state.pc = state.exit_pc;
        if state.exit_reason != EXIT_FAULT {
            state.insn_count = block.insn_count;
        }
    }
}

impl ArmFrontend {
    fn compile_block<B: TcgHostBackend>(
        &mut self,
        backend: &mut B,
        start_pc: u64,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Option<TcgBlock> {
        let mut insns = Vec::new();
        let mut pc = start_pc;
        while insns.len() < 128 {
            let raw = match fetch(pc) {
                Ok(raw) => raw as u32,
                Err(_) => break,
            };
            if raw == 0 {
                break;
            }
            let insn = decode(raw);
            if !is_supported(insn) {
                return None;
            }
            let end = is_block_end(insn);
            insns.push((insn, pc));
            pc += 4;
            if end {
                break;
            }
        }
        if insns.is_empty() {
            return None;
        }
        let end_pc = pc;

        let mut func = block_function("arm_tb", backend);
        let load_ref = backend.declare_helper(&mut func, "helper_load");
        let store_ref = backend.declare_helper(&mut func, "helper_store");
        let sdiv_ref = backend.declare_helper(&mut func, "arm_helper_sdiv");
        let udiv_ref = backend.declare_helper(&mut func, "arm_helper_udiv");
        let fp_ref = backend.declare_helper(&mut func, "arm_helper_fp");
        let frontend_config = backend.target_config();

        let mut terminated = false;
        {
            let mut builder = FunctionBuilder::new(&mut func, &mut self.fb_ctx);
            let (state_ptr, mem_ctx) = begin_block(&mut builder);
            let exit_block = builder.create_block();
            let ctx = EmitCtx {
                state_ptr,
                mem_ctx,
                load_ref,
                store_ref,
                sdiv_ref,
                udiv_ref,
                fp_ref,
                exit_block,
            };

            for (idx, &(insn, insn_pc)) in insns.iter().enumerate() {
                if emit_instruction(&mut builder, &ctx, insn, insn_pc, (idx + 1) as u64) {
                    terminated = true;
                    break;
                }
            }

            if !terminated {
                emit_exit_const(&mut builder, &ctx, end_pc, EXIT_BLOCK_END);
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
            insn_count: insns.len() as u64,
        })
    }
}

/// Facade for the ARM component/tests.
pub struct ArmJitEngine {
    engine: TcgEngine<ArmFrontend, NativeHostBackend>,
}

impl Deref for ArmJitEngine {
    type Target = TcgEngine<ArmFrontend, NativeHostBackend>;

    fn deref(&self) -> &Self::Target {
        &self.engine
    }
}

impl DerefMut for ArmJitEngine {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.engine
    }
}

impl Default for ArmJitEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ArmJitEngine {
    pub fn new() -> Self {
        Self {
            engine: TcgEngine::new(ArmFrontend::new(), native_backend(&helper_symbols())),
        }
    }

    pub fn execute(
        &mut self,
        state: &mut ArmJitState,
        context: &mut ArmHelperContext,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> bool {
        self.execute_bounded(state, context, fetch, u64::MAX)
    }

    /// Run one translation block only when it fits in `max_insns`.
    pub fn execute_bounded(
        &mut self,
        state: &mut ArmJitState,
        context: &mut ArmHelperContext,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
        max_insns: u64,
    ) -> bool {
        let key = ArmKey { pc: state.pc };
        self.engine
            .execute_bounded(state, context, key, fetch, max_insns)
    }
}

pub fn helper_symbols() -> Vec<HelperSymbol> {
    rhetsim_tcg::helper_symbols! {
        "helper_load" => rhetsim_tcg::runtime::helper_load: (I64, I64, I64) -> (I64),
        "helper_store" => rhetsim_tcg::runtime::helper_store: (I64, I64, I64, I64) -> (I64),
        "arm_helper_sdiv" => arm_helper_sdiv: (I64, I64) -> (I64),
        "arm_helper_udiv" => arm_helper_udiv: (I64, I64) -> (I64),
        "arm_helper_fp" => arm_helper_fp: (I64, I64, I64, I64, I64, I64) -> (I64),
    }
}
