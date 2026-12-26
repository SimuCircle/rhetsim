//! Runtime helpers called from JIT-generated code.

use cranelift_codegen::ir::types::{F32, F64, I64};
use rhetsim_tcg::host_backend::HelperSymbol;
use rhetsim_tcg::runtime::HelperContext;

use crate::cpu::state::RiscvCpu;
use crate::isa::fp_math;

use super::state::JitCpuState;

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

/// Inline AMO/LR/SC helper called from translated blocks.
extern "C" fn helper_amo(
    state_ptr: *mut u8,
    ctx_ptr: *mut u8,
    encoded: u64,
    va: u64,
    src: u64,
) -> u64 {
    // SAFETY: generated code passes the live JitCpuState and HelperContext
    // pointers from the standard block ABI.
    let ctx = unsafe { &mut *(ctx_ptr as *mut HelperContext) };
    ctx.fault = 0;
    // SAFETY: HelperContext.cpu_ptr points to the executing RiscvCpu and no
    // Rust reference to it is live during the helper call.
    let cpu = unsafe { &mut *(ctx.cpu_ptr as *mut RiscvCpu) };
    let funct5 = (encoded & 0x1F) as u8;
    let funct3 = ((encoded >> 5) & 0x7) as u8;
    let aq = (encoded >> 8) & 1 != 0;
    let rl = (encoded >> 9) & 1 != 0;
    match cpu.jit_amo_op(funct5, funct3, aq, rl, va, src) {
        Ok(value) => {
            // SAFETY: same live-state contract as above.
            let state = unsafe { &mut *(state_ptr as *mut JitCpuState) };
            state.reservation_active = u64::from(cpu.arch.reservation.is_some());
            value
        }
        Err((cause, tval)) => {
            cpu.jit_fault = Some((cause, tval));
            ctx.fault = 1;
            0
        }
    }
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

pub fn helper_symbols() -> Vec<HelperSymbol> {
    rhetsim_tcg::helper_symbols! {
        "helper_load" => rhetsim_tcg::runtime::helper_load: (I64, I64, I64) -> (I64),
        "helper_store" => rhetsim_tcg::runtime::helper_store: (I64, I64, I64, I64) -> (I64),
        "helper_cbo_zero" => rhetsim_tcg::runtime::helper_cbo_zero: (I64, I64) -> (I64),
        "helper_amo" => helper_amo: (I64, I64, I64, I64, I64) -> (I64),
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
