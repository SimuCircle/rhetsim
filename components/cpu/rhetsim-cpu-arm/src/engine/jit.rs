//! AArch64 JIT frontend (core integer subset).

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I64, I8};
use cranelift_codegen::ir::{Block, FuncRef, InstBuilder, Value};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

use crate::isa::atomic::{apply_atomic, size_mask};
use crate::isa::decode::{
    decode, AtomicOp, Cond, FpOp, FpRound, Instruction, ShiftType, VecOp, WriteBack,
};
use crate::isa::fp::{
    dup_element, dup_general, fp_binary, fp_compare, fp_cvt_from_int, fp_cvt_int, fp_cvt_precision,
    fp_expand_imm, fp_fma, fp_read, fp_unary, fp_write, set_vec_bits, vec_bin, vec_bits, vec_movi,
};
use crate::isa::sysreg::{
    SYSREG_DAIF, SYSREG_ELR_EL1, SYSREG_NZCV, SYSREG_SPSR_EL1, SYSREG_VBAR_EL1,
};
use crate::machine::ops::lse_lock;
use crate::machine::state::ArmCpu;
use rhetsim_tcg::engine::TcgEngine;
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::{HelperSymbol, TcgHostBackend};
use rhetsim_tcg::host_backends::{native_backend, NativeHostBackend};
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};
pub use rhetsim_tcg::runtime::HelperContext;
use rhetsim_tcg::runtime::{begin_block, block_function, execute_block, memflags};
use std::ops::{Deref, DerefMut};

pub const EXIT_BLOCK_END: u64 = 1;
pub const EXIT_SVC: u64 = 2;

/// Compatibility alias for the shared helper context.
pub type ArmHelperContext = HelperContext;

#[repr(C)]
pub struct ArmJitState {
    pub regs: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    /// NZCV in bits [31:28], matching the interpreter's `nzcv` field.
    pub nzcv: u64,
    pub daif: u64,
    pub vbar_el1: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
    pub eret_applied: u64,
    pub exit_reason: u64,
    pub exit_pc: u64,
    pub insn_count: u64,
}

const STATE_SP: i32 = 31 * 8;
const STATE_PC: i32 = STATE_SP + 8;
const STATE_NZCV: i32 = STATE_PC + 8;
const STATE_DAIF: i32 = STATE_NZCV + 8;
const STATE_VBAR: i32 = STATE_DAIF + 8;
const STATE_ELR: i32 = STATE_VBAR + 8;
const STATE_SPSR: i32 = STATE_ELR + 8;
const STATE_ERET_FLAG: i32 = STATE_SPSR + 8;
const STATE_EXIT_REASON: i32 = STATE_ERET_FLAG + 8;
const STATE_EXIT_PC: i32 = STATE_EXIT_REASON + 8;

rhetsim_tcg::assert_state_offsets! {
    ArmJitState;
    sp => STATE_SP as usize,
    pc => STATE_PC as usize,
    nzcv => STATE_NZCV as usize,
    daif => STATE_DAIF as usize,
    vbar_el1 => STATE_VBAR as usize,
    elr_el1 => STATE_ELR as usize,
    spsr_el1 => STATE_SPSR as usize,
    eret_applied => STATE_ERET_FLAG as usize,
    exit_reason => STATE_EXIT_REASON as usize,
    exit_pc => STATE_EXIT_PC as usize,
}

extern "C" fn arm_helper_sdiv(a: u64, b: u64) -> u64 {
    if b == 0 {
        0
    } else {
        (a as i64).wrapping_div(b as i64) as u64
    }
}

extern "C" fn arm_helper_udiv(a: u64, b: u64) -> u64 {
    a.checked_div(b).unwrap_or(0)
}

const FP_HELPER_FP3: u64 = 1;
const FP_HELPER_FP1: u64 = 2;
const FP_HELPER_MOV_REG: u64 = 3;
const FP_HELPER_MOV_IMM: u64 = 4;
const FP_HELPER_CVT_PRECISION: u64 = 5;
const FP_HELPER_MOV_GPR: u64 = 6;
const FP_HELPER_CVT_INT: u64 = 7;
const FP_HELPER_CVT_FP: u64 = 8;
const FP_HELPER_COMPARE: u64 = 9;
const FP_HELPER_CSEL: u64 = 10;
const FP_HELPER_VEC_BIN: u64 = 11;
const FP_HELPER_VEC_MOVI: u64 = 12;
const FP_HELPER_DUP_ELEMENT: u64 = 13;
const FP_HELPER_DUP_GENERAL: u64 = 14;
const FP_HELPER_SET_REG: u64 = 15;
const FP_HELPER_GET_REG: u64 = 16;
const FP_HELPER_ATOMIC: u64 = 17;
const FP_HELPER_CAS: u64 = 18;
const FP_HELPER_DC_ZVA: u64 = 19;
const FP_HELPER_FP_FMA: u64 = 20;

fn fp_op_from_code(code: u64) -> FpOp {
    match code {
        0 => FpOp::Add,
        1 => FpOp::Sub,
        2 => FpOp::Mul,
        3 => FpOp::Div,
        4 => FpOp::Nmul,
        5 => FpOp::Max,
        6 => FpOp::Min,
        7 => FpOp::MaxNm,
        8 => FpOp::MinNm,
        9 => FpOp::Sqrt,
        10 => FpOp::Abs,
        11 => FpOp::Neg,
        12 => FpOp::RoundA,
        13 => FpOp::RoundZ,
        14 => FpOp::RoundM,
        15 => FpOp::RoundP,
        16 => FpOp::RoundN,
        17 => FpOp::RoundI,
        _ => FpOp::Add,
    }
}

fn fp_round_from_code(code: u64) -> FpRound {
    match code {
        0 => FpRound::NearestEven,
        1 => FpRound::Away,
        2 => FpRound::PlusInf,
        3 => FpRound::MinusInf,
        _ => FpRound::Zero,
    }
}

fn vec_op_from_code(code: u64) -> VecOp {
    match code {
        0 => VecOp::Add,
        1 => VecOp::Sub,
        2 => VecOp::And,
        3 => VecOp::Orr,
        4 => VecOp::Eor,
        5 => VecOp::FAdd,
        6 => VecOp::FSub,
        7 => VecOp::FMul,
        8 => VecOp::FDiv,
        9 => VecOp::FMax,
        10 => VecOp::FMin,
        11 => VecOp::FMaxNm,
        12 => VecOp::FMinNm,
        13 => VecOp::Mul,
        14 => VecOp::Mla,
        15 => VecOp::Mls,
        16 => VecOp::Fmla,
        _ => VecOp::Fmls,
    }
}

fn atomic_op_from_code(code: u64) -> AtomicOp {
    match code {
        0 => AtomicOp::Add,
        1 => AtomicOp::Clr,
        2 => AtomicOp::Eor,
        3 => AtomicOp::Set,
        4 => AtomicOp::SMax,
        5 => AtomicOp::SMin,
        6 => AtomicOp::UMax,
        7 => AtomicOp::UMin,
        _ => AtomicOp::Swap,
    }
}

extern "C" fn arm_helper_fp(ctx_ptr: u64, tag: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: helper calls pass the live HelperContext pointer, whose cpu_ptr
    // points at the ArmCpu currently executing the translated block.
    let ctx = unsafe { &mut *(ctx_ptr as *mut HelperContext) };
    // SAFETY: same lifetime contract as helper_load/helper_store; FP/SIMD
    // state lives in the ArmCpu and is not aliased by ArmJitState.
    let cpu = unsafe { &mut *(ctx.cpu_ptr as *mut ArmCpu) };
    match tag {
        FP_HELPER_FP3 => {
            let op = fp_op_from_code(a & 0xFF);
            let dp = (a >> 8) & 1 != 0;
            let rd = ((a >> 9) & 0x1F) as u8;
            let rn = ((a >> 14) & 0x1F) as u8;
            let rm = ((a >> 19) & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let y = fp_read(&cpu.arch.fp_simd, rm, dp);
            let result = fp_binary(op, dp, x, y);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_FP_FMA => {
            let dp = a & 1 != 0;
            let negate = (a >> 1) & 1 != 0;
            let subtract = (a >> 2) & 1 != 0;
            let rd = ((a >> 3) & 0x1F) as u8;
            let rn = ((a >> 8) & 0x1F) as u8;
            let rm = ((a >> 13) & 0x1F) as u8;
            let ra = (b & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let y = fp_read(&cpu.arch.fp_simd, rm, dp);
            let z = fp_read(&cpu.arch.fp_simd, ra, dp);
            let result = fp_fma(dp, x, y, z, negate, subtract);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_FP1 => {
            let op = fp_op_from_code(a & 0xFF);
            let dp = (a >> 8) & 1 != 0;
            let rd = ((a >> 9) & 0x1F) as u8;
            let rn = ((a >> 14) & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let result = fp_unary(op, dp, x, cpu.arch.fp_simd.fpcr);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_MOV_REG => {
            let dp = a & 1 != 0;
            let rd = ((a >> 1) & 0x1F) as u8;
            let rn = ((a >> 6) & 0x1F) as u8;
            let value = fp_read(&cpu.arch.fp_simd, rn, dp);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, value);
            0
        }
        FP_HELPER_MOV_IMM => {
            let imm8 = (a & 0xFF) as u8;
            let dp = (a >> 8) & 1 != 0;
            let rd = ((a >> 9) & 0x1F) as u8;
            let value = fp_expand_imm(imm8, dp);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, value);
            0
        }
        FP_HELPER_CVT_PRECISION => {
            let to_double = a & 1 != 0;
            let rd = ((a >> 1) & 0x1F) as u8;
            let rn = ((a >> 6) & 0x1F) as u8;
            let source = fp_read(&cpu.arch.fp_simd, rn, !to_double);
            let value = fp_cvt_precision(to_double, source);
            fp_write(&mut cpu.arch.fp_simd, rd, to_double, value);
            0
        }
        FP_HELPER_MOV_GPR => {
            let dp = a & 1 != 0;
            let to_fp = (a >> 1) & 1 != 0;
            let fp = ((a >> 2) & 0x1F) as u8;
            if to_fp {
                let value = if dp { b } else { b & 0xFFFF_FFFF };
                fp_write(&mut cpu.arch.fp_simd, fp, dp, value);
                0
            } else {
                let value = fp_read(&cpu.arch.fp_simd, fp, dp);
                if dp {
                    value
                } else {
                    value & 0xFFFF_FFFF
                }
            }
        }
        FP_HELPER_CVT_INT => {
            let dp = a & 1 != 0;
            let sf = (a >> 1) & 1 != 0;
            let unsigned = (a >> 2) & 1 != 0;
            let round = fp_round_from_code((a >> 3) & 7);
            let rn = ((a >> 8) & 0x1F) as u8;
            let source = fp_read(&cpu.arch.fp_simd, rn, dp);
            let result = fp_cvt_int(dp, source, sf, unsigned, round);
            if sf {
                result
            } else {
                result & 0xFFFF_FFFF
            }
        }
        FP_HELPER_CVT_FP => {
            let dp = a & 1 != 0;
            let sf = (a >> 1) & 1 != 0;
            let unsigned = (a >> 2) & 1 != 0;
            let rd = ((a >> 8) & 0x1F) as u8;
            let result = fp_cvt_from_int(dp, b, sf, unsigned);
            fp_write(&mut cpu.arch.fp_simd, rd, dp, result);
            0
        }
        FP_HELPER_COMPARE => {
            let dp = a & 1 != 0;
            let to_zero = (a >> 1) & 1 != 0;
            let rn = ((a >> 2) & 0x1F) as u8;
            let rm = ((a >> 7) & 0x1F) as u8;
            let x = fp_read(&cpu.arch.fp_simd, rn, dp);
            let y = if to_zero {
                0
            } else {
                fp_read(&cpu.arch.fp_simd, rm, dp)
            };
            u64::from(fp_compare(dp, x, y))
        }
        FP_HELPER_CSEL => {
            let dp = a & 1 != 0;
            let rd = ((a >> 1) & 0x1F) as u8;
            let rn = ((a >> 6) & 0x1F) as u8;
            let rm = ((a >> 11) & 0x1F) as u8;
            let value = if b & 1 != 0 {
                fp_read(&cpu.arch.fp_simd, rn, dp)
            } else {
                fp_read(&cpu.arch.fp_simd, rm, dp)
            };
            fp_write(&mut cpu.arch.fp_simd, rd, dp, value);
            0
        }
        FP_HELPER_VEC_BIN => {
            let op = vec_op_from_code(a & 0xFF);
            let size = ((a >> 8) & 3) as u8;
            let q = (a >> 16) & 1 != 0;
            let rd = ((a >> 17) & 0x1F) as u8;
            let rn = ((a >> 22) & 0x1F) as u8;
            let rm = ((a >> 27) & 0x1F) as u8;
            let accum = vec_bits(&cpu.arch.fp_simd, rd);
            let av = vec_bits(&cpu.arch.fp_simd, rn);
            let bv = vec_bits(&cpu.arch.fp_simd, rm);
            let result = vec_bin(op, size, q, accum, av, bv);
            set_vec_bits(&mut cpu.arch.fp_simd, rd, result);
            0
        }
        FP_HELPER_VEC_MOVI => {
            let imm8 = (a & 0xFF) as u8;
            let cmode = ((a >> 8) & 0xF) as u8;
            let op = (a >> 12) & 1 != 0;
            let q = (a >> 13) & 1 != 0;
            let rd = ((a >> 14) & 0x1F) as u8;
            if let Some((bits, _)) = vec_movi(q, imm8, cmode, op) {
                set_vec_bits(&mut cpu.arch.fp_simd, rd, bits);
            }
            0
        }
        FP_HELPER_DUP_ELEMENT => {
            let q = a & 1 != 0;
            let size = ((a >> 1) & 3) as u8;
            let lane = ((a >> 3) & 0xF) as u8;
            let rd = ((a >> 7) & 0x1F) as u8;
            let rn = ((a >> 12) & 0x1F) as u8;
            let bits = dup_element(&cpu.arch.fp_simd, q, rn, size, lane);
            set_vec_bits(&mut cpu.arch.fp_simd, rd, bits);
            0
        }
        FP_HELPER_DUP_GENERAL => {
            let q = a & 1 != 0;
            let size = ((a >> 1) & 3) as u8;
            let rd = ((a >> 3) & 0x1F) as u8;
            let value = if size == 3 { b } else { b & 0xFFFF_FFFF };
            let bits = dup_general(q, value, size);
            set_vec_bits(&mut cpu.arch.fp_simd, rd, bits);
            0
        }
        FP_HELPER_SET_REG => {
            let reg = (a & 0x1F) as usize;
            cpu.arch.fp_simd.v[reg] = [b, c];
            0
        }
        FP_HELPER_GET_REG => {
            let reg = (a & 0x1F) as usize;
            let word = (b & 1) as usize;
            cpu.arch.fp_simd.v[reg][word]
        }
        FP_HELPER_ATOMIC => {
            let size = (a & 0xFF) as u8;
            let op = atomic_op_from_code((a >> 8) & 0xFF);
            let _guard = lse_lock().lock().unwrap_or_else(|err| err.into_inner());
            let old = cpu.mem_read(b, usize::from(size)) & size_mask(size);
            let new = apply_atomic(op, old, c, size);
            cpu.mem_write(b, usize::from(size), new);
            old
        }
        FP_HELPER_CAS => {
            let size = (a & 0xFF) as u8;
            let _guard = lse_lock().lock().unwrap_or_else(|err| err.into_inner());
            let old = cpu.mem_read(b, usize::from(size)) & size_mask(size);
            if old == (c & size_mask(size)) {
                cpu.mem_write(b, usize::from(size), d & size_mask(size));
            }
            old
        }
        FP_HELPER_DC_ZVA => {
            let base = a & !63;
            for offset in (0..64u64).step_by(8) {
                cpu.mem_write(base + offset, 8, 0);
            }
            0
        }
        _ => 0,
    }
}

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
        state.insn_count = block.insn_count;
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

            for &(insn, insn_pc) in &insns {
                if emit_instruction(&mut builder, &ctx, insn, insn_pc) {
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
        let key = ArmKey { pc: state.pc };
        self.engine.execute(state, context, key, fetch)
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

struct EmitCtx {
    state_ptr: Value,
    mem_ctx: Value,
    load_ref: FuncRef,
    store_ref: FuncRef,
    sdiv_ref: FuncRef,
    udiv_ref: FuncRef,
    fp_ref: FuncRef,
    exit_block: Block,
}

fn iconst(builder: &mut FunctionBuilder, value: u64) -> Value {
    builder.ins().iconst(I64, value as i64)
}

fn load_state(builder: &mut FunctionBuilder, state_ptr: Value, offset: i32) -> Value {
    builder.ins().load(I64, memflags(), state_ptr, offset)
}

fn store_state(builder: &mut FunctionBuilder, state_ptr: Value, offset: i32, value: Value) {
    builder.ins().store(memflags(), value, state_ptr, offset);
}

fn load_gpr(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8) -> Value {
    if reg == 31 {
        iconst(builder, 0)
    } else {
        load_state(builder, state_ptr, (reg as i32) * 8)
    }
}

fn load_gpr_or_sp(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8) -> Value {
    if reg == 31 {
        load_state(builder, state_ptr, STATE_SP)
    } else {
        load_state(builder, state_ptr, (reg as i32) * 8)
    }
}

fn store_gpr(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8, value: Value) {
    if reg != 31 {
        store_state(builder, state_ptr, (reg as i32) * 8, value);
    }
}

fn store_gpr_or_sp(builder: &mut FunctionBuilder, state_ptr: Value, reg: u8, value: Value) {
    if reg == 31 {
        store_state(builder, state_ptr, STATE_SP, value);
    } else {
        store_gpr(builder, state_ptr, reg, value);
    }
}

fn trunc(builder: &mut FunctionBuilder, value: Value, sf: bool) -> Value {
    if sf {
        value
    } else {
        builder.ins().band_imm_s(value, 0xFFFF_FFFF)
    }
}

fn emit_exit_const(builder: &mut FunctionBuilder, ctx: &EmitCtx, exit_pc: u64, reason: u64) {
    let pc = iconst(builder, exit_pc);
    store_state(builder, ctx.state_ptr, STATE_EXIT_PC, pc);
    let reason = iconst(builder, reason);
    store_state(builder, ctx.state_ptr, STATE_EXIT_REASON, reason);
}

fn emit_exit_value(builder: &mut FunctionBuilder, ctx: &EmitCtx, exit_pc: Value, reason: u64) {
    store_state(builder, ctx.state_ptr, STATE_EXIT_PC, exit_pc);
    let reason = iconst(builder, reason);
    store_state(builder, ctx.state_ptr, STATE_EXIT_REASON, reason);
}

fn call_fp_helper(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    tag: u64,
    a: Value,
    b: Value,
    c: Value,
    d: Value,
) -> Value {
    let tag = iconst(builder, tag);
    let call = builder
        .ins()
        .call(ctx.fp_ref, &[ctx.mem_ctx, tag, a, b, c, d]);
    builder.inst_results(call)[0]
}

fn call_fp_const(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    tag: u64,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
) -> Value {
    let av = iconst(builder, a);
    let bv = iconst(builder, b);
    let cv = iconst(builder, c);
    let dv = iconst(builder, d);
    call_fp_helper(builder, ctx, tag, av, bv, cv, dv)
}

fn emit_fp_mem_load(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    addr: Value,
    bytes: u64,
    reg: u8,
) {
    let reg_val = iconst(builder, u64::from(reg));
    let zero = iconst(builder, 0);
    if bytes == 16 {
        let lo = call_load(builder, ctx, addr, 8);
        let next = iconst(builder, 8);
        let hi_addr = builder.ins().iadd(addr, next);
        let hi = call_load(builder, ctx, hi_addr, 8);
        call_fp_helper(builder, ctx, FP_HELPER_SET_REG, reg_val, lo, hi, zero);
    } else {
        let value = call_load(builder, ctx, addr, bytes);
        call_fp_helper(builder, ctx, FP_HELPER_SET_REG, reg_val, value, zero, zero);
    }
}

fn emit_fp_mem_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    addr: Value,
    bytes: u64,
    reg: u8,
) {
    let reg_val = iconst(builder, u64::from(reg));
    let zero = iconst(builder, 0);
    let one = iconst(builder, 1);
    if bytes == 16 {
        let lo = call_fp_helper(builder, ctx, FP_HELPER_GET_REG, reg_val, zero, zero, zero);
        call_store(builder, ctx, addr, 8, lo);
        let next = iconst(builder, 8);
        let hi_addr = builder.ins().iadd(addr, next);
        let hi = call_fp_helper(builder, ctx, FP_HELPER_GET_REG, reg_val, one, zero, zero);
        call_store(builder, ctx, hi_addr, 8, hi);
    } else {
        let value = call_fp_helper(builder, ctx, FP_HELPER_GET_REG, reg_val, zero, zero, zero);
        call_store(builder, ctx, addr, bytes, value);
    }
}

fn emit_instruction(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    insn: Instruction,
    insn_pc: u64,
) -> bool {
    match insn {
        Instruction::MovZ { sf, rd, imm, hw } => {
            let value = (imm as u64) << (hw as u64 * 16);
            let raw = iconst(builder, value);
            let value = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::MovK { sf, rd, imm, hw } => {
            let old = load_gpr(builder, ctx.state_ptr, rd);
            let mask = !(0xFFFFu64 << (hw as u64 * 16));
            let old = builder.ins().band_imm_s(old, mask as i64);
            let value = builder
                .ins()
                .bor_imm_s(old, ((imm as u64) << (hw as u64 * 16)) as i64);
            let value = trunc(builder, value, sf);
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::MovN { sf, rd, imm, hw } => {
            let value = !((imm as u64) << (hw as u64 * 16));
            let raw = iconst(builder, value);
            let value = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::AddImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr_or_sp(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr_or_sp(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AddsImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            emit_add_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubsImm {
            sf,
            rd,
            rn,
            imm,
            shift,
        } => {
            let a = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let b = iconst(builder, (imm as u64) << if shift { 12 } else { 0 });
            emit_sub_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AddReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AddsReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            emit_add_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().iadd(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::SubsReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            emit_sub_flags(builder, ctx, a, b, sf);
            let __raw = builder.ins().isub(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AndReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().band(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::OrrReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().bor(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::EorReg {
            sf,
            rd,
            rn,
            rm,
            shift,
            amount,
        } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let rm_value = load_gpr(builder, ctx.state_ptr, rm);
            let b = shifted(builder, rm_value, shift, amount, sf);
            let __raw = builder.ins().bxor(a, b);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AndImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().band_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::OrrImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().bor_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::EorImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().bxor_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::AndsImm { sf, rd, rn, imm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let __raw = builder.ins().band_imm_s(a, imm as i64);
            let result = trunc(builder, __raw, sf);
            emit_logic_flags(builder, ctx, result, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Madd { sf, rd, rn, rm, ra } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let b = load_gpr(builder, ctx.state_ptr, rm);
            let c = load_gpr(builder, ctx.state_ptr, ra);
            let product = builder.ins().imul(a, b);
            let __raw = builder.ins().iadd(c, product);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Msub { sf, rd, rn, rm, ra } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let b = load_gpr(builder, ctx.state_ptr, rm);
            let c = load_gpr(builder, ctx.state_ptr, ra);
            let product = builder.ins().imul(a, b);
            let __raw = builder.ins().isub(c, product);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Sdiv { sf, rd, rn, rm } => {
            let mut a = load_gpr(builder, ctx.state_ptr, rn);
            let mut b = load_gpr(builder, ctx.state_ptr, rm);
            if !sf {
                a = sign_extend_for_asr(builder, a, false);
                b = sign_extend_for_asr(builder, b, false);
            }
            let call = builder.ins().call(ctx.sdiv_ref, &[a, b]);
            let raw = builder.inst_results(call)[0];
            let result = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Udiv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let b = load_gpr(builder, ctx.state_ptr, rm);
            let a = trunc(builder, a, sf);
            let b = trunc(builder, b, sf);
            let call = builder.ins().call(ctx.udiv_ref, &[a, b]);
            let raw = builder.inst_results(call)[0];
            let result = trunc(builder, raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Lslv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let a = trunc(builder, a, sf);
            let raw_shift = load_gpr(builder, ctx.state_ptr, rm);
            let shift = builder
                .ins()
                .band_imm_s(raw_shift, if sf { 63 } else { 31 });
            let __raw = builder.ins().ishl(a, shift);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Lsrv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let a = trunc(builder, a, sf);
            let raw_shift = load_gpr(builder, ctx.state_ptr, rm);
            let shift = builder
                .ins()
                .band_imm_s(raw_shift, if sf { 63 } else { 31 });
            let __raw = builder.ins().ushr(a, shift);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::Asrv { sf, rd, rn, rm } => {
            let a = load_gpr(builder, ctx.state_ptr, rn);
            let raw_shift = load_gpr(builder, ctx.state_ptr, rm);
            let shift = builder
                .ins()
                .band_imm_s(raw_shift, if sf { 63 } else { 31 });
            let a = sign_extend_for_asr(builder, a, sf);
            let __raw = builder.ins().sshr(a, shift);
            let result = trunc(builder, __raw, sf);
            store_gpr(builder, ctx.state_ptr, rd, result);
        }
        Instruction::LdrImm {
            sf,
            rt,
            rn,
            offset,
            wb,
        } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: if sf { 8 } else { 4 },
                    sign_extend: false,
                },
            );
        }
        Instruction::StrImm {
            sf,
            rt,
            rn,
            offset,
            wb,
        } => {
            emit_store(builder, ctx, rt, rn, offset, wb, if sf { 8 } else { 4 });
        }
        Instruction::LdrbImm { rt, rn, offset, wb } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: 1,
                    sign_extend: false,
                },
            );
        }
        Instruction::StrbImm { rt, rn, offset, wb } => {
            emit_store(builder, ctx, rt, rn, offset, wb, 1);
        }
        Instruction::LdrhImm { rt, rn, offset, wb } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: 2,
                    sign_extend: false,
                },
            );
        }
        Instruction::StrhImm { rt, rn, offset, wb } => {
            emit_store(builder, ctx, rt, rn, offset, wb, 2);
        }
        Instruction::LdrswImm { rt, rn, offset, wb } => {
            emit_load(
                builder,
                ctx,
                LoadEmit {
                    rt,
                    rn,
                    offset,
                    wb,
                    size: 4,
                    sign_extend: true,
                },
            );
        }
        Instruction::LdrLit { sf, rt, offset } => {
            let addr = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let value = call_load(builder, ctx, addr, if sf { 8 } else { 4 });
            let value = trunc(builder, value, sf);
            store_gpr(builder, ctx.state_ptr, rt, value);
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
            let (addr, writeback) = address(builder, ctx, rn, offset, wb);
            let first = call_load(builder, ctx, addr, size);
            let second_addr = builder.ins().iadd_imm_s(addr, size as i64);
            let second = call_load(builder, ctx, second_addr, size);
            let first = trunc(builder, first, sf);
            let second = trunc(builder, second, sf);
            store_gpr(builder, ctx.state_ptr, rt, first);
            store_gpr(builder, ctx.state_ptr, rt2, second);
            if let Some(value) = writeback {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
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
            let (addr, writeback) = address(builder, ctx, rn, offset, wb);
            let first = load_gpr(builder, ctx.state_ptr, rt);
            call_store(builder, ctx, addr, size, first);
            let second_addr = builder.ins().iadd_imm_s(addr, size as i64);
            let second = load_gpr(builder, ctx.state_ptr, rt2);
            call_store(builder, ctx, second_addr, size, second);
            if let Some(value) = writeback {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::B { offset } => {
            emit_exit_const(
                builder,
                ctx,
                insn_pc.wrapping_add(offset as u64),
                EXIT_BLOCK_END,
            );
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Bl { offset } => {
            let lr = iconst(builder, insn_pc.wrapping_add(4));
            store_gpr(builder, ctx.state_ptr, 30, lr);
            emit_exit_const(
                builder,
                ctx,
                insn_pc.wrapping_add(offset as u64),
                EXIT_BLOCK_END,
            );
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Br { rn } => {
            let target = load_gpr(builder, ctx.state_ptr, rn);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Blr { rn } => {
            let target = load_gpr(builder, ctx.state_ptr, rn);
            let lr = iconst(builder, insn_pc.wrapping_add(4));
            store_gpr(builder, ctx.state_ptr, 30, lr);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Ret { rn } => {
            let target = load_gpr(builder, ctx.state_ptr, rn);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::BCond { cond, offset } => {
            let taken = cond_value(builder, ctx, cond);
            let target = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let fallthrough = iconst(builder, insn_pc.wrapping_add(4));
            let next = builder.ins().select(taken, target, fallthrough);
            emit_exit_value(builder, ctx, next, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Cbz { sf, rt, offset } => {
            let value = load_gpr(builder, ctx.state_ptr, rt);
            let value = trunc(builder, value, sf);
            let zero = builder.ins().icmp_imm_s(IntCC::Equal, value, 0);
            let target = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let fallthrough = iconst(builder, insn_pc.wrapping_add(4));
            let next = builder.ins().select(zero, target, fallthrough);
            emit_exit_value(builder, ctx, next, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Cbnz { sf, rt, offset } => {
            let value = load_gpr(builder, ctx.state_ptr, rt);
            let value = trunc(builder, value, sf);
            let nonzero = builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
            let target = iconst(builder, insn_pc.wrapping_add(offset as u64));
            let fallthrough = iconst(builder, insn_pc.wrapping_add(4));
            let next = builder.ins().select(nonzero, target, fallthrough);
            emit_exit_value(builder, ctx, next, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Adr { rd, offset } => {
            let value = iconst(builder, insn_pc.wrapping_add(offset as u64));
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::Adrp { rd, offset } => {
            let base = insn_pc & !0xFFF;
            let value = iconst(builder, base.wrapping_add(offset as u64));
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::Mrs { rt, sysreg } => {
            let value = match sysreg {
                SYSREG_NZCV => load_state(builder, ctx.state_ptr, STATE_NZCV),
                SYSREG_DAIF => load_state(builder, ctx.state_ptr, STATE_DAIF),
                SYSREG_VBAR_EL1 => load_state(builder, ctx.state_ptr, STATE_VBAR),
                SYSREG_ELR_EL1 => load_state(builder, ctx.state_ptr, STATE_ELR),
                SYSREG_SPSR_EL1 => load_state(builder, ctx.state_ptr, STATE_SPSR),
                _ => return false,
            };
            store_gpr(builder, ctx.state_ptr, rt, value);
        }
        Instruction::Msr { rt, sysreg } => {
            let value = load_gpr(builder, ctx.state_ptr, rt);
            match sysreg {
                SYSREG_NZCV => {
                    let value = builder.ins().band_imm_s(value, 0xF000_0000);
                    store_state(builder, ctx.state_ptr, STATE_NZCV, value);
                }
                SYSREG_DAIF => {
                    let value = builder.ins().band_imm_s(value, 0x3C0);
                    store_state(builder, ctx.state_ptr, STATE_DAIF, value);
                }
                SYSREG_VBAR_EL1 => store_state(builder, ctx.state_ptr, STATE_VBAR, value),
                SYSREG_ELR_EL1 => store_state(builder, ctx.state_ptr, STATE_ELR, value),
                SYSREG_SPSR_EL1 => store_state(builder, ctx.state_ptr, STATE_SPSR, value),
                _ => return false,
            }
        }
        Instruction::Eret => {
            let target = load_state(builder, ctx.state_ptr, STATE_ELR);
            let spsr = load_state(builder, ctx.state_ptr, STATE_SPSR);
            let nzcv = builder.ins().band_imm_s(spsr, 0xF000_0000);
            store_state(builder, ctx.state_ptr, STATE_NZCV, nzcv);
            let daif = builder.ins().band_imm_s(spsr, 0x3C0);
            store_state(builder, ctx.state_ptr, STATE_DAIF, daif);
            let eret_flag = iconst(builder, 1);
            store_state(builder, ctx.state_ptr, STATE_ERET_FLAG, eret_flag);
            emit_exit_value(builder, ctx, target, EXIT_BLOCK_END);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Wfi => {}
        Instruction::Nop => {}
        Instruction::Svc { .. } => {
            emit_exit_const(builder, ctx, insn_pc, EXIT_SVC);
            builder.ins().jump(ctx.exit_block, &[]);
            return true;
        }
        Instruction::Fp3 { op, dp, rd, rn, rm } => {
            let packed = (op as u64)
                | (u64::from(dp) << 8)
                | (u64::from(rd) << 9)
                | (u64::from(rn) << 14)
                | (u64::from(rm) << 19);
            call_fp_const(builder, ctx, FP_HELPER_FP3, packed, 0, 0, 0);
        }
        Instruction::FpFma {
            dp,
            rd,
            rn,
            rm,
            ra,
            negate,
            subtract,
        } => {
            let packed = u64::from(dp)
                | (u64::from(negate) << 1)
                | (u64::from(subtract) << 2)
                | (u64::from(rd) << 3)
                | (u64::from(rn) << 8)
                | (u64::from(rm) << 13);
            let packed = iconst(builder, packed);
            let ra_val = iconst(builder, u64::from(ra));
            let zero = iconst(builder, 0);
            call_fp_helper(builder, ctx, FP_HELPER_FP_FMA, packed, ra_val, zero, zero);
        }
        Instruction::Fp1 { op, dp, rd, rn } => {
            let packed =
                (op as u64) | (u64::from(dp) << 8) | (u64::from(rd) << 9) | (u64::from(rn) << 14);
            call_fp_const(builder, ctx, FP_HELPER_FP1, packed, 0, 0, 0);
        }
        Instruction::FpMovReg { dp, rd, rn } => {
            let packed = u64::from(dp) | (u64::from(rd) << 1) | (u64::from(rn) << 6);
            call_fp_const(builder, ctx, FP_HELPER_MOV_REG, packed, 0, 0, 0);
        }
        Instruction::FpMovImm { dp, rd, imm8 } => {
            let packed = u64::from(imm8) | (u64::from(dp) << 8) | (u64::from(rd) << 9);
            call_fp_const(builder, ctx, FP_HELPER_MOV_IMM, packed, 0, 0, 0);
        }
        Instruction::FpCvtPrecision { to_double, rd, rn } => {
            let packed = u64::from(to_double) | (u64::from(rd) << 1) | (u64::from(rn) << 6);
            call_fp_const(builder, ctx, FP_HELPER_CVT_PRECISION, packed, 0, 0, 0);
        }
        Instruction::FpMovGpr { dp, to_fp, gpr, fp } => {
            let packed = u64::from(dp) | (u64::from(to_fp) << 1) | (u64::from(fp) << 2);
            let packed_val = iconst(builder, packed);
            if to_fp {
                let value = load_gpr(builder, ctx.state_ptr, gpr);
                let zero = iconst(builder, 0);
                call_fp_helper(
                    builder,
                    ctx,
                    FP_HELPER_MOV_GPR,
                    packed_val,
                    value,
                    zero,
                    zero,
                );
            } else {
                let zero = iconst(builder, 0);
                let value = call_fp_helper(
                    builder,
                    ctx,
                    FP_HELPER_MOV_GPR,
                    packed_val,
                    zero,
                    zero,
                    zero,
                );
                store_gpr(builder, ctx.state_ptr, gpr, value);
            }
        }
        Instruction::FpCvtInt {
            dp,
            sf,
            unsigned,
            round,
            rd,
            rn,
        } => {
            let packed = u64::from(dp)
                | (u64::from(sf) << 1)
                | (u64::from(unsigned) << 2)
                | ((round as u64) << 3)
                | (u64::from(rn) << 8);
            let value = call_fp_const(builder, ctx, FP_HELPER_CVT_INT, packed, 0, 0, 0);
            let value = if sf {
                value
            } else {
                builder.ins().band_imm_s(value, 0xFFFF_FFFF)
            };
            store_gpr(builder, ctx.state_ptr, rd, value);
        }
        Instruction::FpCvtFp {
            dp,
            sf,
            unsigned,
            rd,
            rn,
        } => {
            let packed = u64::from(dp)
                | (u64::from(sf) << 1)
                | (u64::from(unsigned) << 2)
                | (u64::from(rd) << 8);
            let value = load_gpr(builder, ctx.state_ptr, rn);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            call_fp_helper(builder, ctx, FP_HELPER_CVT_FP, packed, value, zero, zero);
        }
        Instruction::FpCompare {
            dp,
            rn,
            rm,
            to_zero,
            signal,
        } => {
            let _ = signal;
            let packed = u64::from(dp)
                | (u64::from(to_zero) << 1)
                | (u64::from(rn) << 2)
                | (u64::from(rm) << 7);
            let nzcv = call_fp_const(builder, ctx, FP_HELPER_COMPARE, packed, 0, 0, 0);
            store_state(builder, ctx.state_ptr, STATE_NZCV, nzcv);
        }
        Instruction::FpCsel {
            dp,
            rd,
            rn,
            rm,
            cond,
        } => {
            let packed =
                u64::from(dp) | (u64::from(rd) << 1) | (u64::from(rn) << 6) | (u64::from(rm) << 11);
            let cond_val = cond_value(builder, ctx, cond);
            let cond64 = builder.ins().uextend(I64, cond_val);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            call_fp_helper(builder, ctx, FP_HELPER_CSEL, packed, cond64, zero, zero);
        }
        Instruction::FpLdr {
            bytes,
            rt,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_load(builder, ctx, addr, u64::from(bytes), rt);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpStr {
            bytes,
            rt,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_store(builder, ctx, addr, u64::from(bytes), rt);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpLdp {
            bytes,
            rt,
            rt2,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_load(builder, ctx, addr, u64::from(bytes), rt);
            let step = iconst(builder, u64::from(bytes));
            let second = builder.ins().iadd(addr, step);
            emit_fp_mem_load(builder, ctx, second, u64::from(bytes), rt2);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::FpStp {
            bytes,
            rt,
            rt2,
            rn,
            offset,
            wb,
        } => {
            let (addr, update) = address(builder, ctx, rn, offset, wb);
            emit_fp_mem_store(builder, ctx, addr, u64::from(bytes), rt);
            let step = iconst(builder, u64::from(bytes));
            let second = builder.ins().iadd(addr, step);
            emit_fp_mem_store(builder, ctx, second, u64::from(bytes), rt2);
            if let Some(value) = update {
                store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
            }
        }
        Instruction::VecBin {
            op,
            size,
            q,
            rd,
            rn,
            rm,
        } => {
            let packed = (op as u64)
                | (u64::from(size) << 8)
                | (u64::from(q) << 16)
                | (u64::from(rd) << 17)
                | (u64::from(rn) << 22)
                | (u64::from(rm) << 27);
            call_fp_const(builder, ctx, FP_HELPER_VEC_BIN, packed, 0, 0, 0);
        }
        Instruction::VecMovi {
            q,
            rd,
            imm8,
            cmode,
            op,
        } => {
            let packed = u64::from(imm8)
                | (u64::from(cmode) << 8)
                | (u64::from(op) << 12)
                | (u64::from(q) << 13)
                | (u64::from(rd) << 14);
            call_fp_const(builder, ctx, FP_HELPER_VEC_MOVI, packed, 0, 0, 0);
        }
        Instruction::VecDupElement {
            q,
            rd,
            rn,
            size,
            lane,
        } => {
            let packed = u64::from(q)
                | (u64::from(size) << 1)
                | (u64::from(lane) << 3)
                | (u64::from(rd) << 7)
                | (u64::from(rn) << 12);
            call_fp_const(builder, ctx, FP_HELPER_DUP_ELEMENT, packed, 0, 0, 0);
        }
        Instruction::VecDupGeneral { q, rd, rn, size } => {
            let packed = u64::from(q) | (u64::from(size) << 1) | (u64::from(rd) << 3);
            let value = load_gpr(builder, ctx.state_ptr, rn);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            call_fp_helper(
                builder,
                ctx,
                FP_HELPER_DUP_GENERAL,
                packed,
                value,
                zero,
                zero,
            );
        }
        Instruction::NeonLd1 {
            q,
            rt,
            size: _,
            rn,
            post,
            post_rm,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let bytes = if q { 16u64 } else { 8u64 };
            emit_fp_mem_load(builder, ctx, addr, bytes, rt);
            if post {
                let offset = if post_rm == 31 {
                    iconst(builder, bytes)
                } else {
                    load_gpr_or_sp(builder, ctx.state_ptr, post_rm)
                };
                let updated = builder.ins().iadd(addr, offset);
                store_gpr_or_sp(builder, ctx.state_ptr, rn, updated);
            }
        }
        Instruction::NeonSt1 {
            q,
            rt,
            size: _,
            rn,
            post,
            post_rm,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let bytes = if q { 16u64 } else { 8u64 };
            emit_fp_mem_store(builder, ctx, addr, bytes, rt);
            if post {
                let offset = if post_rm == 31 {
                    iconst(builder, bytes)
                } else {
                    load_gpr_or_sp(builder, ctx.state_ptr, post_rm)
                };
                let updated = builder.ins().iadd(addr, offset);
                store_gpr_or_sp(builder, ctx.state_ptr, rn, updated);
            }
        }
        Instruction::Atomic {
            size,
            acquire: _,
            release: _,
            rs,
            op,
            rn,
            rt,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let operand = load_gpr(builder, ctx.state_ptr, rs);
            let packed = u64::from(size) | ((op as u64) << 8);
            let zero = iconst(builder, 0);
            let packed = iconst(builder, packed);
            let old = call_fp_helper(builder, ctx, FP_HELPER_ATOMIC, packed, addr, operand, zero);
            store_gpr(builder, ctx.state_ptr, rt, old);
        }
        Instruction::Cas {
            size,
            acquire: _,
            release: _,
            rs,
            rt,
            rn,
        } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let expected = load_gpr(builder, ctx.state_ptr, rs);
            let new = load_gpr(builder, ctx.state_ptr, rt);
            let size_val = iconst(builder, u64::from(size));
            let old = call_fp_helper(builder, ctx, FP_HELPER_CAS, size_val, addr, expected, new);
            store_gpr(builder, ctx.state_ptr, rs, old);
        }
        Instruction::Ldapr { size, rt, rn } => {
            let addr = load_gpr_or_sp(builder, ctx.state_ptr, rn);
            let value = call_load(builder, ctx, addr, u64::from(size));
            store_gpr(builder, ctx.state_ptr, rt, value);
        }
        Instruction::CacheOp { op1, crm, op2, rt } => {
            if op1 == 3 && crm == 4 && op2 == 1 {
                let addr = load_gpr(builder, ctx.state_ptr, rt);
                let zero = iconst(builder, 0);
                call_fp_helper(builder, ctx, FP_HELPER_DC_ZVA, addr, zero, zero, zero);
            }
            // Other DC maintenance operations are no-ops for the coherent model.
        }
        _ => return false,
    }
    false
}

fn is_supported(insn: Instruction) -> bool {
    match insn {
        Instruction::AddImm { .. }
        | Instruction::SubImm { .. }
        | Instruction::AddsImm { .. }
        | Instruction::SubsImm { .. }
        | Instruction::MovZ { .. }
        | Instruction::MovK { .. }
        | Instruction::MovN { .. }
        | Instruction::AndImm { .. }
        | Instruction::OrrImm { .. }
        | Instruction::EorImm { .. }
        | Instruction::AndsImm { .. }
        | Instruction::Madd { .. }
        | Instruction::Msub { .. }
        | Instruction::Sdiv { .. }
        | Instruction::Udiv { .. }
        | Instruction::Lslv { .. }
        | Instruction::Lsrv { .. }
        | Instruction::Asrv { .. }
        | Instruction::LdrImm { .. }
        | Instruction::StrImm { .. }
        | Instruction::LdrLit { .. }
        | Instruction::Ldp { .. }
        | Instruction::Stp { .. }
        | Instruction::LdrbImm { .. }
        | Instruction::StrbImm { .. }
        | Instruction::LdrhImm { .. }
        | Instruction::StrhImm { .. }
        | Instruction::LdrswImm { .. }
        | Instruction::B { .. }
        | Instruction::Bl { .. }
        | Instruction::Br { .. }
        | Instruction::Blr { .. }
        | Instruction::Ret { .. }
        | Instruction::BCond { .. }
        | Instruction::Cbz { .. }
        | Instruction::Cbnz { .. }
        | Instruction::Svc { .. }
        | Instruction::Nop
        | Instruction::Wfi
        | Instruction::Eret
        | Instruction::Adr { .. }
        | Instruction::Adrp { .. } => true,
        Instruction::Mrs { sysreg, .. } | Instruction::Msr { sysreg, .. } => {
            supported_sysreg(sysreg)
        }
        Instruction::AddReg { shift, .. }
        | Instruction::SubReg { shift, .. }
        | Instruction::AddsReg { shift, .. }
        | Instruction::SubsReg { shift, .. }
        | Instruction::AndReg { shift, .. }
        | Instruction::OrrReg { shift, .. }
        | Instruction::EorReg { shift, .. } => shift != ShiftType::Ror,
        Instruction::Fp3 { .. }
        | Instruction::FpFma { .. }
        | Instruction::Fp1 { .. }
        | Instruction::FpMovReg { .. }
        | Instruction::FpMovImm { .. }
        | Instruction::FpMovGpr { .. }
        | Instruction::FpCvtPrecision { .. }
        | Instruction::FpCvtInt { .. }
        | Instruction::FpCvtFp { .. }
        | Instruction::FpCompare { .. }
        | Instruction::FpCsel { .. }
        | Instruction::FpLdr { .. }
        | Instruction::FpStr { .. }
        | Instruction::FpLdp { .. }
        | Instruction::FpStp { .. }
        | Instruction::VecBin { .. }
        | Instruction::VecMovi { .. }
        | Instruction::VecDupElement { .. }
        | Instruction::VecDupGeneral { .. }
        | Instruction::NeonLd1 { .. }
        | Instruction::NeonSt1 { .. }
        | Instruction::Atomic { .. }
        | Instruction::Cas { .. }
        | Instruction::Ldapr { .. } => true,
        Instruction::CacheOp { crm, .. } => crm != 5 && crm != 1,
        _ => false,
    }
}

fn supported_sysreg(sysreg: u16) -> bool {
    matches!(
        sysreg,
        SYSREG_NZCV | SYSREG_DAIF | SYSREG_VBAR_EL1 | SYSREG_ELR_EL1 | SYSREG_SPSR_EL1
    )
}

fn is_block_end(insn: Instruction) -> bool {
    matches!(
        insn,
        Instruction::B { .. }
            | Instruction::Bl { .. }
            | Instruction::Br { .. }
            | Instruction::Blr { .. }
            | Instruction::Ret { .. }
            | Instruction::BCond { .. }
            | Instruction::Cbz { .. }
            | Instruction::Cbnz { .. }
            | Instruction::Svc { .. }
            | Instruction::Eret
    )
}

fn call_load(builder: &mut FunctionBuilder, ctx: &EmitCtx, addr: Value, size: u64) -> Value {
    let size = iconst(builder, size);
    let call = builder.ins().call(ctx.load_ref, &[ctx.mem_ctx, addr, size]);
    builder.inst_results(call)[0]
}

fn call_store(builder: &mut FunctionBuilder, ctx: &EmitCtx, addr: Value, size: u64, value: Value) {
    let size = iconst(builder, size);
    let _ = builder
        .ins()
        .call(ctx.store_ref, &[ctx.mem_ctx, addr, size, value]);
}

fn address(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    rn: u8,
    offset: i64,
    wb: WriteBack,
) -> (Value, Option<Value>) {
    let base = load_gpr_or_sp(builder, ctx.state_ptr, rn);
    match wb {
        WriteBack::None => (builder.ins().iadd_imm_s(base, offset), None),
        WriteBack::Pre => {
            let addr = builder.ins().iadd_imm_s(base, offset);
            (addr, Some(addr))
        }
        WriteBack::Post => (base, Some(builder.ins().iadd_imm_s(base, offset))),
    }
}

#[derive(Clone, Copy)]
struct LoadEmit {
    rt: u8,
    rn: u8,
    offset: i64,
    wb: WriteBack,
    size: u64,
    sign_extend: bool,
}

fn emit_load(builder: &mut FunctionBuilder, ctx: &EmitCtx, op: LoadEmit) {
    let LoadEmit {
        rt,
        rn,
        offset,
        wb,
        size,
        sign_extend,
    } = op;
    let (addr, writeback) = address(builder, ctx, rn, offset, wb);
    let mut value = call_load(builder, ctx, addr, size);
    if sign_extend {
        value = builder.ins().ishl_imm_s(value, 32);
        value = builder.ins().sshr_imm_s(value, 32);
    } else if size < 8 {
        value = builder.ins().band_imm_s(
            value,
            if size == 4 {
                0xFFFF_FFFF
            } else {
                (1i64 << (size * 8)) - 1
            },
        );
    }
    store_gpr(builder, ctx.state_ptr, rt, value);
    if let Some(value) = writeback {
        store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
    }
}

fn emit_store(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    rt: u8,
    rn: u8,
    offset: i64,
    wb: WriteBack,
    size: u64,
) {
    let (addr, writeback) = address(builder, ctx, rn, offset, wb);
    let value = load_gpr(builder, ctx.state_ptr, rt);
    call_store(builder, ctx, addr, size, value);
    if let Some(value) = writeback {
        store_gpr_or_sp(builder, ctx.state_ptr, rn, value);
    }
}

fn shifted(
    builder: &mut FunctionBuilder,
    value: Value,
    shift: ShiftType,
    amount: u8,
    sf: bool,
) -> Value {
    let amount = (amount as u32 % if sf { 64 } else { 32 }) as i64;
    let value = trunc(builder, value, sf);
    match shift {
        ShiftType::Lsl => builder.ins().ishl_imm_s(value, amount),
        ShiftType::Lsr => builder.ins().ushr_imm_s(value, amount),
        ShiftType::Asr => {
            let value = sign_extend_for_asr(builder, value, sf);
            builder.ins().sshr_imm_s(value, amount)
        }
        ShiftType::Ror => value,
    }
}

fn sign_extend_for_asr(builder: &mut FunctionBuilder, value: Value, sf: bool) -> Value {
    if sf {
        value
    } else {
        let shifted = builder.ins().ishl_imm_s(value, 32);
        builder.ins().sshr_imm_s(shifted, 32)
    }
}

fn emit_add_flags(builder: &mut FunctionBuilder, ctx: &EmitCtx, a: Value, b: Value, sf: bool) {
    let a = trunc(builder, a, sf);
    let b = trunc(builder, b, sf);
    let raw = builder.ins().iadd(a, b);
    let result = trunc(builder, raw, sf);
    let bit = if sf { 63 } else { 31 };
    let shifted = builder.ins().ushr_imm_s(result, bit);
    let n = builder.ins().band_imm_s(shifted, 1);
    let z_bool = builder.ins().icmp_imm_s(IntCC::Equal, result, 0);
    let z = builder.ins().uextend(I64, z_bool);
    let c_bool = builder.ins().icmp(IntCC::UnsignedLessThan, result, a);
    let c = builder.ins().uextend(I64, c_bool);
    let not_b = builder.ins().bnot(b);
    let xor_ab = builder.ins().bxor(a, not_b);
    let xor_ar = builder.ins().bxor(a, result);
    let overflow = builder.ins().band(xor_ab, xor_ar);
    let shifted = builder.ins().ushr_imm_s(overflow, bit);
    let v = builder.ins().band_imm_s(shifted, 1);
    store_nzcv(builder, ctx, n, z, c, v);
}

fn emit_sub_flags(builder: &mut FunctionBuilder, ctx: &EmitCtx, a: Value, b: Value, sf: bool) {
    let a = trunc(builder, a, sf);
    let b = trunc(builder, b, sf);
    let raw = builder.ins().isub(a, b);
    let result = trunc(builder, raw, sf);
    let bit = if sf { 63 } else { 31 };
    let shifted = builder.ins().ushr_imm_s(result, bit);
    let n = builder.ins().band_imm_s(shifted, 1);
    let z_bool = builder.ins().icmp_imm_s(IntCC::Equal, result, 0);
    let z = builder.ins().uextend(I64, z_bool);
    let c_bool = builder.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, a, b);
    let c = builder.ins().uextend(I64, c_bool);
    let xor_ab = builder.ins().bxor(a, b);
    let xor_ar = builder.ins().bxor(a, result);
    let overflow = builder.ins().band(xor_ab, xor_ar);
    let shifted = builder.ins().ushr_imm_s(overflow, bit);
    let v = builder.ins().band_imm_s(shifted, 1);
    store_nzcv(builder, ctx, n, z, c, v);
}

fn emit_logic_flags(builder: &mut FunctionBuilder, ctx: &EmitCtx, result: Value, sf: bool) {
    let bit = if sf { 63 } else { 31 };
    let shifted = builder.ins().ushr_imm_s(result, bit);
    let n = builder.ins().band_imm_s(shifted, 1);
    let z_bool = builder.ins().icmp_imm_s(IntCC::Equal, result, 0);
    let z = builder.ins().uextend(I64, z_bool);
    let zero = iconst(builder, 0);
    store_nzcv(builder, ctx, n, z, zero, zero);
}

fn store_nzcv(
    builder: &mut FunctionBuilder,
    ctx: &EmitCtx,
    n: Value,
    z: Value,
    c: Value,
    v: Value,
) {
    let n = builder.ins().ishl_imm_s(n, 31);
    let z = builder.ins().ishl_imm_s(z, 30);
    let c = builder.ins().ishl_imm_s(c, 29);
    let v = builder.ins().ishl_imm_s(v, 28);
    let nz = builder.ins().bor(n, z);
    let cv = builder.ins().bor(c, v);
    let value = builder.ins().bor(nz, cv);
    store_state(builder, ctx.state_ptr, STATE_NZCV, value);
}

fn cond_value(builder: &mut FunctionBuilder, ctx: &EmitCtx, cond: Cond) -> Value {
    let nzcv = load_state(builder, ctx.state_ptr, STATE_NZCV);
    let shifted = builder.ins().ushr_imm_s(nzcv, 31);
    let n = builder.ins().band_imm_s(shifted, 1);
    let shifted = builder.ins().ushr_imm_s(nzcv, 30);
    let z = builder.ins().band_imm_s(shifted, 1);
    let shifted = builder.ins().ushr_imm_s(nzcv, 29);
    let c = builder.ins().band_imm_s(shifted, 1);
    let shifted = builder.ins().ushr_imm_s(nzcv, 28);
    let v = builder.ins().band_imm_s(shifted, 1);
    let n = builder.ins().icmp_imm_s(IntCC::NotEqual, n, 0);
    let z = builder.ins().icmp_imm_s(IntCC::NotEqual, z, 0);
    let c = builder.ins().icmp_imm_s(IntCC::NotEqual, c, 0);
    let v = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
    // Conditions are I8 booleans; bitwise NOT would leave 0xFE for false.
    let ne = builder.ins().bxor_imm_s(z, 1);
    let cc = builder.ins().bxor_imm_s(c, 1);
    let pl = builder.ins().bxor_imm_s(n, 1);
    let vc = builder.ins().bxor_imm_s(v, 1);
    match cond {
        Cond::Eq => z,
        Cond::Ne => ne,
        Cond::Cs => c,
        Cond::Cc => cc,
        Cond::Mi => n,
        Cond::Pl => pl,
        Cond::Vs => v,
        Cond::Vc => vc,
        Cond::Hi => builder.ins().band(c, ne),
        Cond::Ls => builder.ins().bor(cc, z),
        Cond::Ge => builder.ins().icmp(IntCC::Equal, n, v),
        Cond::Lt => {
            let ge = builder.ins().icmp(IntCC::Equal, n, v);
            builder.ins().bxor_imm_s(ge, 1)
        }
        Cond::Gt => {
            let ge = builder.ins().icmp(IntCC::Equal, n, v);
            builder.ins().band(ne, ge)
        }
        Cond::Le => {
            let ge = builder.ins().icmp(IntCC::Equal, n, v);
            let lt = builder.ins().bxor_imm_s(ge, 1);
            builder.ins().bor(z, lt)
        }
        Cond::Al | Cond::Nv => builder.ins().iconst(I8, 1),
    }
}
