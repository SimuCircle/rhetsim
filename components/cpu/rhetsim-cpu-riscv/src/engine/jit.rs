use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee32, Ieee64};
use cranelift_codegen::ir::types::*;
use cranelift_codegen::ir::{Block, BlockArg, FuncRef, InstBuilder, Value};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

use crate::isa::decode::{decode, decode_compressed, Instruction};
use crate::isa::fp_math;
use crate::isa::profile::RiscvCpuType;
use rhetsim_tcg::engine::TcgEngine;
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::{HelperSymbol, TcgHostBackend};
use rhetsim_tcg::host_backends::{native_backend, NativeHostBackend};
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};
pub use rhetsim_tcg::runtime::HelperContext;
use rhetsim_tcg::runtime::{begin_block, block_function, execute_block, memflags};
use std::ops::{Deref, DerefMut};

const EXIT_ECALL: u64 = 1;
const EXIT_TRAP: u64 = 2;
const EXIT_BLOCK_END: u64 = 3;
const EXIT_CSR: u64 = 4;
const EXIT_MRET: u64 = 5;
const EXIT_SRET: u64 = 6;
const EXIT_WFI: u64 = 7;
const EXIT_SFENCE: u64 = 8;
const EXIT_AMO: u64 = 9;
const EXIT_FENCEI: u64 = 10;
const EXIT_EBREAK: u64 = 11;
const EXIT_FAULT: u64 = 12;
const EXIT_FENCE: u64 = 13;

#[repr(C)]
pub struct JitCpuState {
    pub regs: [u64; 32],
    pub pc: u64,
    pub exit_reason: u64,
    pub exit_pc: u64,
    pub _pad: u64,
    pub insn_count: u64,
    pub raw_insn: u64,
    /// Pointer to the CPU's 32 floating-point register bit patterns.
    ///
    /// Keeping the FP registers behind a pointer avoids copying 256 bytes on
    /// every translation-block entry; only `fcsr` and `fp_dirty` travel by
    /// value.
    pub fregs: *mut u64,
    /// `fcsr` (fflags | frm | fcsr) as read at block entry.
    pub fcsr: u64,
    /// Set by translated code when an FP instruction retires.
    pub fp_dirty: u64,
    /// `mstatus.FS` (`MSTATUS_FS_MASK`); FP instructions trap when zero.
    pub fs: u64,
}

// The generated code accesses these fields at hard-coded offsets.
rhetsim_tcg::assert_state_offsets! {
    JitCpuState;
    pc => 256,
    exit_reason => 264,
    exit_pc => 272,
    insn_count => 288,
    raw_insn => 296,
    fregs => 304,
    fcsr => 312,
    fp_dirty => 320,
    fs => 328,
}

// Cranelift's x86-64 backend lowers `fma` to the libm `fma`/`fmaf` libcalls
// unless the native-FMA ISA flag is enabled. Route those libcalls back to
// Rust's fused multiply-add so JIT and interpreter share one implementation.
extern "C" fn helper_fma_f64(a: f64, b: f64, c: f64) -> f64 {
    fp_math::fma_f64(a, b, c)
}

extern "C" fn helper_fma_f32(a: f32, b: f32, c: f32) -> f32 {
    fp_math::fma_f32(a, b, c)
}

extern "C" fn helper_fp_begin(state: *mut u8, rm: u64) {
    let frm = {
        // SAFETY: generated code passes the live `JitCpuState` pointer from
        // the block ABI.
        let state = unsafe { &*(state as *const JitCpuState) };
        ((state.fcsr >> 5) & 0x7) as u8
    };
    fp_math::begin(rm as u8, frm);
}

extern "C" fn helper_fp_end(state: *mut u8) {
    let flags = fp_math::end();
    // SAFETY: same live-state contract as `helper_fp_begin`.
    let state = unsafe { &mut *(state as *mut JitCpuState) };
    state.fcsr |= flags as u64;
}

extern "C" fn helper_fcvt_to_int(state: *mut u8, value_bits: u64, kind: u64, rm: u64) -> u64 {
    let frm = {
        // SAFETY: generated code passes the live `JitCpuState` pointer from
        // the block ABI.
        let state = unsafe { &*(state as *const JitCpuState) };
        ((state.fcsr >> 5) & 0x7) as u8
    };
    let (result, flags) =
        fp_math::fcvt_to_int(f64::from_bits(value_bits), kind as u8, rm as u8, frm);
    // SAFETY: same live-state contract as `helper_fp_begin`.
    let state = unsafe { &mut *(state as *mut JitCpuState) };
    state.fcsr |= flags as u64;
    result
}

extern "C" fn helper_fcvt_from_int(
    state: *mut u8,
    value: u64,
    kind: u64,
    is_double: u64,
    rm: u64,
) -> u64 {
    let frm = {
        // SAFETY: generated code passes the live `JitCpuState` pointer from
        // the block ABI.
        let state = unsafe { &*(state as *const JitCpuState) };
        ((state.fcsr >> 5) & 0x7) as u8
    };
    let (bits, flags) = fp_math::fcvt_from_int(value, kind as u8, is_double != 0, rm as u8, frm);
    // SAFETY: same live-state contract as `helper_fp_begin`.
    let state = unsafe { &mut *(state as *mut JitCpuState) };
    state.fcsr |= flags as u64;
    bits
}

extern "C" fn helper_fcvt_fmt(
    state: *mut u8,
    bits: u64,
    from_double: u64,
    to_double: u64,
    rm: u64,
) -> u64 {
    let frm = {
        // SAFETY: generated code passes the live `JitCpuState` pointer from
        // the block ABI.
        let state = unsafe { &*(state as *const JitCpuState) };
        ((state.fcsr >> 5) & 0x7) as u8
    };
    let (out, flags) = fp_math::fcvt_fmt(bits, from_double != 0, to_double != 0, rm as u8, frm);
    // SAFETY: same live-state contract as `helper_fp_begin`.
    let state = unsafe { &mut *(state as *mut JitCpuState) };
    state.fcsr |= flags as u64;
    out
}

fn clmul_bits(a: u64, b: u64) -> (u64, u64) {
    let mut lo = 0u64;
    let mut hi = 0u64;
    for i in 0..64 {
        if (b >> i) & 1 != 0 {
            lo ^= a << i;
            if i != 0 {
                hi ^= a >> (64 - i);
            }
        }
    }
    (lo, hi)
}

extern "C" fn helper_clmul(a: u64, b: u64) -> u64 {
    clmul_bits(a, b).0
}

extern "C" fn helper_clmulh(a: u64, b: u64) -> u64 {
    clmul_bits(a, b).1
}

extern "C" fn helper_clmulr(a: u64, b: u64) -> u64 {
    let (lo, hi) = clmul_bits(a, b);
    (lo >> 63) | (hi << 1)
}

// State offsets used by generated code.
const STATE_FREGS: i32 = 304;
const STATE_FCSR: i32 = 312;
const STATE_FP_DIRTY: i32 = 320;
const STATE_FS: i32 = 328;

pub use crate::isa::mmu::{FastTlbEntry, FAST_TLB_MASK, FAST_TLB_SIZE};

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub struct TbKey {
    pc: u64,
    priv_mode: u8,
    satp: u64,
}

impl TbKey {
    /// Build a translation-block key for a guest PC and translation context.
    pub fn new(pc: u64, priv_mode: u8, satp: u64) -> Self {
        Self {
            pc,
            priv_mode,
            satp,
        }
    }
}

/// Cheap hash for the direct-mapped cache: `pc` dominates, while privilege
/// and `satp` distinguish otherwise identical guest PCs.
fn tb_cache_index(key: &TbKey) -> usize {
    let mixed = key.pc.rotate_left(7).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ key.satp.rotate_left(23)
        ^ key.priv_mode as u64;
    (mixed >> 32) as usize
}

/// RISC-V frontend: decode, lower to Cranelift IR, and run compiled blocks.
pub struct RiscvFrontend {
    compressed: bool,
    /// MTTCG mode: guest FENCE becomes a block exit so the interpreter emits
    /// a host store/load barrier.
    smp: bool,
    fb_ctx: FunctionBuilderContext,
    tb_counter: u64,
}

impl RiscvFrontend {
    pub fn new(cpu_type: RiscvCpuType) -> Self {
        Self {
            compressed: cpu_type.has_compressed(),
            smp: false,
            fb_ctx: FunctionBuilderContext::new(),
            tb_counter: 0,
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

            // T-Head vendor instructions other than the sync barrier and all
            // vector instructions execute in the interpreter.
            if matches!(insn, Instruction::Thead { .. } | Instruction::Vector { .. }) {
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
            pc += size;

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
                match insn {
                    Instruction::Lui { rd, imm } => {
                        if *rd != 0 {
                            let val = builder.ins().iconst(I64, *imm);
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::Auipc { rd, imm } => {
                        if *rd != 0 {
                            let result = insn_pc.wrapping_add(*imm as u64);
                            let val = builder.ins().iconst(I64, result as i64);
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::OpImm {
                        funct3,
                        rd,
                        rs1,
                        imm,
                        funct7,
                    } => {
                        if *rd != 0 {
                            let src = load_reg(&mut builder, state_ptr, *rs1);
                            let shamt = (*imm as u64) & 0x3F;
                            let val = match funct3 {
                                0 => {
                                    let iv = builder.ins().iconst(I64, *imm);
                                    builder.ins().iadd(src, iv)
                                }
                                1 => {
                                    let sh = builder.ins().iconst(I64, shamt as i64);
                                    builder.ins().ishl(src, sh)
                                }
                                2 => {
                                    let iv = builder.ins().iconst(I64, *imm);
                                    let cmp = builder.ins().icmp(IntCC::SignedLessThan, src, iv);
                                    builder.ins().uextend(I64, cmp)
                                }
                                3 => {
                                    let iv = builder.ins().iconst(I64, *imm);
                                    let cmp = builder.ins().icmp(IntCC::UnsignedLessThan, src, iv);
                                    builder.ins().uextend(I64, cmp)
                                }
                                4 => {
                                    let iv = builder.ins().iconst(I64, *imm);
                                    builder.ins().bxor(src, iv)
                                }
                                5 => {
                                    let sh = builder.ins().iconst(I64, shamt as i64);
                                    if funct7 & 0x20 != 0 {
                                        builder.ins().sshr(src, sh)
                                    } else {
                                        builder.ins().ushr(src, sh)
                                    }
                                }
                                6 => {
                                    let iv = builder.ins().iconst(I64, *imm);
                                    builder.ins().bor(src, iv)
                                }
                                7 => {
                                    let iv = builder.ins().iconst(I64, *imm);
                                    builder.ins().band(src, iv)
                                }
                                _ => src,
                            };
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::Op {
                        funct3,
                        funct7,
                        rd,
                        rs1,
                        rs2,
                    } => {
                        if *rd != 0 {
                            let a = load_reg(&mut builder, state_ptr, *rs1);
                            let b = load_reg(&mut builder, state_ptr, *rs2);
                            let val = if *funct7 == 0x01 {
                                emit_m_op(&mut builder, *funct3, a, b)
                            } else {
                                match (funct3, funct7) {
                                    (0, 0x00) => builder.ins().iadd(a, b),
                                    (0, 0x20) => builder.ins().isub(a, b),
                                    (1, 0x00) => {
                                        let mask = builder.ins().iconst(I64, 0x3F);
                                        let sh = builder.ins().band(b, mask);
                                        builder.ins().ishl(a, sh)
                                    }
                                    (2, 0x00) => {
                                        let cmp = builder.ins().icmp(IntCC::SignedLessThan, a, b);
                                        builder.ins().uextend(I64, cmp)
                                    }
                                    (3, 0x00) => {
                                        let cmp = builder.ins().icmp(IntCC::UnsignedLessThan, a, b);
                                        builder.ins().uextend(I64, cmp)
                                    }
                                    (4, 0x00) => builder.ins().bxor(a, b),
                                    (5, 0x00) => {
                                        let mask = builder.ins().iconst(I64, 0x3F);
                                        let sh = builder.ins().band(b, mask);
                                        builder.ins().ushr(a, sh)
                                    }
                                    (5, 0x20) => {
                                        let mask = builder.ins().iconst(I64, 0x3F);
                                        let sh = builder.ins().band(b, mask);
                                        builder.ins().sshr(a, sh)
                                    }
                                    (6, 0x00) => builder.ins().bor(a, b),
                                    (7, 0x00) => builder.ins().band(a, b),
                                    _ => a,
                                }
                            };
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::OpImm32 {
                        funct3,
                        rd,
                        rs1,
                        imm,
                        funct7,
                    } => {
                        if *rd != 0 {
                            let src64 = load_reg(&mut builder, state_ptr, *rs1);
                            let src = builder.ins().ireduce(I32, src64);
                            let shamt = (*imm as u32) & 0x1F;
                            let val32 = match funct3 {
                                0 => {
                                    let iv = builder.ins().iconst(I64, *imm as i32 as i64);
                                    let iv32 = builder.ins().ireduce(I32, iv);
                                    builder.ins().iadd(src, iv32)
                                }
                                1 => {
                                    let sh = builder.ins().iconst(I64, shamt as i64);
                                    let sh32 = builder.ins().ireduce(I32, sh);
                                    builder.ins().ishl(src, sh32)
                                }
                                5 => {
                                    let sh = builder.ins().iconst(I64, shamt as i64);
                                    let sh32 = builder.ins().ireduce(I32, sh);
                                    if funct7 & 0x20 != 0 {
                                        builder.ins().sshr(src, sh32)
                                    } else {
                                        builder.ins().ushr(src, sh32)
                                    }
                                }
                                _ => src,
                            };
                            let val = builder.ins().sextend(I64, val32);
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::Op32 {
                        funct3,
                        funct7,
                        rd,
                        rs1,
                        rs2,
                    } => {
                        if *rd != 0 {
                            let a64 = load_reg(&mut builder, state_ptr, *rs1);
                            let b64 = load_reg(&mut builder, state_ptr, *rs2);
                            let a = builder.ins().ireduce(I32, a64);
                            let b = builder.ins().ireduce(I32, b64);
                            let val32 = if *funct7 == 0x01 {
                                emit_m32_op(&mut builder, *funct3, a, b)
                            } else {
                                match (funct3, funct7) {
                                    (0, 0x00) => builder.ins().iadd(a, b),
                                    (0, 0x20) => builder.ins().isub(a, b),
                                    (1, 0x00) => {
                                        let mask = builder.ins().iconst(I64, 0x1F);
                                        let m32 = builder.ins().ireduce(I32, mask);
                                        let sh = builder.ins().band(b, m32);
                                        builder.ins().ishl(a, sh)
                                    }
                                    (5, 0x00) => {
                                        let mask = builder.ins().iconst(I64, 0x1F);
                                        let m32 = builder.ins().ireduce(I32, mask);
                                        let sh = builder.ins().band(b, m32);
                                        builder.ins().ushr(a, sh)
                                    }
                                    (5, 0x20) => {
                                        let mask = builder.ins().iconst(I64, 0x1F);
                                        let m32 = builder.ins().ireduce(I32, mask);
                                        let sh = builder.ins().band(b, m32);
                                        builder.ins().sshr(a, sh)
                                    }
                                    _ => a,
                                }
                            };
                            let val = builder.ins().sextend(I64, val32);
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::Load {
                        funct3,
                        rd,
                        rs1,
                        offset,
                    } => {
                        let base = load_reg(&mut builder, state_ptr, *rs1);
                        let off_val = builder.ins().iconst(I64, *offset);
                        let va = builder.ins().iadd(base, off_val);
                        let size_val = match funct3 {
                            0 | 4 => 1i64,
                            1 | 5 => 2,
                            2 | 6 => 4,
                            3 => 8,
                            _ => 1,
                        };
                        let raw_val =
                            emit_guest_load(&mut builder, &emit, va, size_val, insn_pc, idx + 1);
                        if *rd != 0 {
                            let val = match funct3 {
                                0 => {
                                    let v = builder.ins().ireduce(I8, raw_val);
                                    builder.ins().sextend(I64, v)
                                }
                                1 => {
                                    let v = builder.ins().ireduce(I16, raw_val);
                                    builder.ins().sextend(I64, v)
                                }
                                2 => {
                                    let v = builder.ins().ireduce(I32, raw_val);
                                    builder.ins().sextend(I64, v)
                                }
                                3 => raw_val,
                                4 => {
                                    let m = builder.ins().iconst(I64, 0xFF);
                                    builder.ins().band(raw_val, m)
                                }
                                5 => {
                                    let m = builder.ins().iconst(I64, 0xFFFF);
                                    builder.ins().band(raw_val, m)
                                }
                                6 => {
                                    let m = builder.ins().iconst(I64, 0xFFFF_FFFFi64);
                                    builder.ins().band(raw_val, m)
                                }
                                _ => raw_val,
                            };
                            builder
                                .ins()
                                .store(memflags(), val, state_ptr, (*rd as i32) * 8);
                        }
                    }

                    Instruction::Store {
                        funct3,
                        rs1,
                        rs2,
                        offset,
                    } => {
                        let base = load_reg(&mut builder, state_ptr, *rs1);
                        let off_val = builder.ins().iconst(I64, *offset);
                        let va = builder.ins().iadd(base, off_val);
                        let val = load_reg(&mut builder, state_ptr, *rs2);
                        let size_val = match funct3 {
                            0 => 1i64,
                            1 => 2,
                            2 => 4,
                            3 => 8,
                            _ => 1,
                        };
                        emit_guest_store(&mut builder, &emit, va, size_val, val, insn_pc, idx + 1);
                    }

                    Instruction::Jal { rd, offset } => {
                        if *rd != 0 {
                            let link = builder.ins().iconst(I64, (insn_pc + insn_size) as i64);
                            builder
                                .ins()
                                .store(memflags(), link, state_ptr, (*rd as i32) * 8);
                        }
                        let target = insn_pc.wrapping_add(*offset as u64);
                        emit_exit_with_pc(&mut builder, state_ptr, target, EXIT_BLOCK_END, idx + 1);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }

                    Instruction::Jalr { rd, rs1, offset } => {
                        let base = load_reg(&mut builder, state_ptr, *rs1);
                        if *rd != 0 {
                            let link = builder.ins().iconst(I64, (insn_pc + insn_size) as i64);
                            builder
                                .ins()
                                .store(memflags(), link, state_ptr, (*rd as i32) * 8);
                        }
                        let off_val = builder.ins().iconst(I64, *offset);
                        let target = builder.ins().iadd(base, off_val);
                        let mask = builder.ins().iconst(I64, !1i64);
                        let target = builder.ins().band(target, mask);
                        // pc offset = 32*8 = 256
                        builder.ins().store(memflags(), target, state_ptr, 256);
                        let exit = builder.ins().iconst(I64, EXIT_BLOCK_END as i64);
                        builder.ins().store(memflags(), exit, state_ptr, 264);
                        let count = builder.ins().iconst(I64, (idx + 1) as i64);
                        builder.ins().store(memflags(), count, state_ptr, 288);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }

                    Instruction::Branch {
                        funct3,
                        rs1,
                        rs2,
                        offset,
                    } => {
                        let a = load_reg(&mut builder, state_ptr, *rs1);
                        let b = load_reg(&mut builder, state_ptr, *rs2);
                        let cc = match funct3 {
                            0 => IntCC::Equal,
                            1 => IntCC::NotEqual,
                            4 => IntCC::SignedLessThan,
                            5 => IntCC::SignedGreaterThanOrEqual,
                            6 => IntCC::UnsignedLessThan,
                            7 => IntCC::UnsignedGreaterThanOrEqual,
                            _ => IntCC::Equal,
                        };
                        let cond = builder.ins().icmp(cc, a, b);
                        let taken_block = builder.create_block();
                        let not_taken_block = builder.create_block();
                        builder
                            .ins()
                            .brif(cond, taken_block, &[], not_taken_block, &[]);

                        builder.switch_to_block(taken_block);
                        builder.seal_block(taken_block);
                        let target = insn_pc.wrapping_add(*offset as u64);
                        emit_exit_with_pc(&mut builder, state_ptr, target, EXIT_BLOCK_END, idx + 1);
                        builder.ins().jump(exit_block, &[]);

                        builder.switch_to_block(not_taken_block);
                        builder.seal_block(not_taken_block);
                        emit_exit_with_pc(
                            &mut builder,
                            state_ptr,
                            insn_pc + insn_size,
                            EXIT_BLOCK_END,
                            idx + 1,
                        );
                        builder.ins().jump(exit_block, &[]);

                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }

                    Instruction::Ecall => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_ECALL, idx + 1, 0);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::Ebreak => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_EBREAK, idx + 1, 0);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::Mret => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_MRET, idx, raw);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::Sret => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_SRET, idx, raw);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::Wfi => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_WFI, idx, raw);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::SfenceVma { .. } => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_SFENCE, idx, raw);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::Csr { .. } => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_CSR, idx, raw);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::Amo { .. } => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_AMO, idx, raw);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::FenceI => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_FENCEI, idx, 0);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                    Instruction::FpLoad {
                        width,
                        rd,
                        rs1,
                        offset,
                    } => emit_fp_load(
                        &mut builder,
                        &emit,
                        *width,
                        *rd,
                        *rs1,
                        *offset,
                        EmitPoint::new(insn_pc, idx + 1),
                    ),

                    Instruction::FpStore {
                        width,
                        rs1,
                        rs2,
                        offset,
                    } => emit_fp_store(
                        &mut builder,
                        &emit,
                        *width,
                        *rs1,
                        *rs2,
                        *offset,
                        EmitPoint::new(insn_pc, idx + 1),
                    ),

                    Instruction::FpOp {
                        funct7,
                        funct3,
                        rd,
                        rs1,
                        rs2,
                    } => emit_fp_op(
                        &mut builder,
                        &emit,
                        EmitFpOp {
                            funct7: *funct7,
                            funct3: *funct3,
                            rd: *rd,
                            rs1: *rs1,
                            rs2: *rs2,
                        },
                        EmitPoint::new(insn_pc, idx + 1),
                    ),

                    Instruction::FpFma {
                        opcode,
                        funct7,
                        rm,
                        rd,
                        rs1,
                        rs2,
                        rs3,
                    } => emit_fp_fma(
                        &mut builder,
                        &emit,
                        EmitFpFma {
                            opcode: *opcode,
                            funct7: *funct7,
                            rm: *rm,
                            rd: *rd,
                            rs1: *rs1,
                            rs2: *rs2,
                            rs3: *rs3,
                        },
                        EmitPoint::new(insn_pc, idx + 1),
                    ),

                    Instruction::Bitmanip {
                        opcode,
                        funct7,
                        funct3,
                        rd,
                        rs1,
                        rs2,
                    } => emit_bitmanip(
                        &mut builder,
                        &emit,
                        EmitBitmanip {
                            opcode: *opcode,
                            funct7: *funct7,
                            funct3: *funct3,
                            rd: *rd,
                            rs1: *rs1,
                            rs2: *rs2,
                        },
                        EmitPoint::new(insn_pc, idx + 1),
                    ),

                    Instruction::BitmanipImm {
                        opcode,
                        funct3,
                        rd,
                        rs1,
                        funct12,
                    } => emit_bitmanip_imm(
                        &mut builder,
                        &emit,
                        EmitBitmanipImm {
                            opcode: *opcode,
                            funct3: *funct3,
                            rd: *rd,
                            rs1: *rs1,
                            funct12: *funct12,
                        },
                        EmitPoint::new(insn_pc, idx + 1),
                    ),

                    Instruction::Cbo { op, rs1 } => {
                        emit_cbo(&mut builder, &emit, *op, *rs1, insn_pc, idx + 1)
                    }

                    Instruction::TheadSync => { /* no architectural state */ }
                    Instruction::Thead { .. } | Instruction::Vector { .. } => return None,
                    Instruction::Fence => {
                        if self.smp {
                            emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_FENCE, idx, 0);
                            builder.ins().jump(exit_block, &[]);
                            let nb = builder.create_block();
                            builder.switch_to_block(nb);
                            builder.seal_block(nb);
                        }
                    }
                    Instruction::Unknown(_) => {
                        emit_exit_insn(&mut builder, state_ptr, insn_pc, EXIT_TRAP, idx + 1, 0);
                        builder.ins().jump(exit_block, &[]);
                        let nb = builder.create_block();
                        builder.switch_to_block(nb);
                        builder.seal_block(nb);
                    }
                }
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
        self.compile_block(backend, key.pc, fetch)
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

    pub fn execute(
        &mut self,
        state: &mut JitCpuState,
        helper_ctx: &mut HelperContext,
        priv_mode: u8,
        satp: u64,
        fetch_fn: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> bool {
        let key = TbKey {
            pc: state.pc,
            priv_mode,
            satp,
        };
        self.engine.execute(state, helper_ctx, key, fetch_fn)
    }
}

pub fn helper_symbols() -> Vec<HelperSymbol> {
    rhetsim_tcg::helper_symbols! {
        "helper_load" => rhetsim_tcg::runtime::helper_load: (I64, I64, I64) -> (I64),
        "helper_store" => rhetsim_tcg::runtime::helper_store: (I64, I64, I64, I64) -> (I64),
        "helper_cbo_zero" => rhetsim_tcg::runtime::helper_cbo_zero: (I64, I64) -> (I64),
        "helper_clmul" => helper_clmul: (I64, I64) -> (I64),
        "helper_clmulh" => helper_clmulh: (I64, I64) -> (I64),
        "helper_clmulr" => helper_clmulr: (I64, I64) -> (I64),
        "fma" => helper_fma_f64: (F64, F64, F64) -> (F64),
        "fmaf" => helper_fma_f32: (F32, F32, F32) -> (F32),
        "helper_fp_begin" => helper_fp_begin: (I64, I64) -> (),
        "helper_fp_end" => helper_fp_end: (I64) -> (),
        "helper_fcvt_to_int" => helper_fcvt_to_int: (I64, I64, I64, I64) -> (I64),
        "helper_fcvt_from_int" => helper_fcvt_from_int: (I64, I64, I64, I64, I64) -> (I64),
        "helper_fcvt_fmt" => helper_fcvt_fmt: (I64, I64, I64, I64, I64) -> (I64),
    }
}

mod emit;
use emit::*;
