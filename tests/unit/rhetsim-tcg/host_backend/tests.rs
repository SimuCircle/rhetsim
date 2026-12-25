//! TcgHostBackend contract tests.
//!
//! A fixed IR block is compiled through each backend and executed on the
//! matching host; cross-target backends are compile-checked on the other host.

use cranelift_codegen::ir::types::I64;
use cranelift_codegen::ir::{
    AbiParam, Function, InstBuilder, MemFlagsData, Signature, UserFuncName,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use rhetsim_tcg::host_backend::TcgHostBackend;
use rhetsim_tcg::host_backends::{aarch64, native_backend, x86_64};
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};

const INPUT: u64 = 7;
const DELTA: u64 = 42;
const EXPECTED: u64 = INPUT + DELTA;

fn fixed_block<B: TcgHostBackend>(backend: &B) -> TcgBlock {
    let mut signature = Signature::new(backend.call_conv());
    signature.params.push(AbiParam::new(I64));
    signature.params.push(AbiParam::new(I64));
    let mut function =
        Function::with_name_signature(UserFuncName::testcase("contract_block"), signature);
    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut function, &mut fb_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);
        let state = builder.block_params(entry)[0];
        let flags = MemFlagsData::new();
        let value = builder.ins().load(I64, flags, state, 0);
        let delta = builder.ins().iconst(I64, DELTA as i64);
        let sum = builder.ins().iadd(value, delta);
        builder.ins().store(flags, sum, state, 8);
        builder.ins().return_(&[]);
        builder.finalize(backend.target_config());
    }
    TcgBlock {
        function,
        guest_pc: 0x1000,
        guest_end_pc: 0x1004,
        insn_count: 1,
    }
}

/// # Safety
///
/// `state` and `context` must point to the exact ABI buffers the compiled
/// block expects, and the block must have been validated for the host.
unsafe fn execute(state: *mut u64, context: *mut u8, block: &CompiledBlock) {
    type BlockFn = unsafe extern "C" fn(*mut u64, *mut u8);
    let code: BlockFn = std::mem::transmute(block.code);
    code(state, context);
}

fn check_metadata<B: TcgHostBackend>(backend: &B, expected_arch: &str) {
    assert_eq!(backend.arch_name(), expected_arch);
    assert_eq!(
        backend.call_conv(),
        backend.target_config().default_call_conv
    );
}

#[test]
fn native_backend_contract() {
    let mut backend = native_backend(&[]);
    #[cfg(target_arch = "x86_64")]
    check_metadata(&backend, "cranelift-x86_64");
    #[cfg(target_arch = "aarch64")]
    check_metadata(&backend, "cranelift-aarch64");

    let block = fixed_block(&backend);
    let compiled = backend.compile(block).expect("fixed IR block compiles");
    assert!(!compiled.code.is_null());
    let mut state = [INPUT, 0u64];
    let mut context = 0u8;
    // SAFETY: `state`/`context` are the test's ABI buffers and `compiled` was
    // produced by the matching backend for this architecture.
    unsafe { execute(state.as_mut_ptr(), &mut context, &compiled) };
    assert_eq!(state[1], EXPECTED);
}

#[test]
fn x86_64_backend_contract() {
    let mut backend = x86_64::CraneliftJitBackend::new(&[]);
    check_metadata(&backend, "cranelift-x86_64");
    let block = fixed_block(&backend);
    let compiled = backend.compile(block).expect("fixed IR block compiles");
    assert!(!compiled.code.is_null());
    #[cfg(target_arch = "x86_64")]
    {
        let mut state = [INPUT, 0u64];
        let mut context = 0u8;
        // SAFETY: `state`/`context` are the test's ABI buffers and `compiled` was
        // produced by the matching backend for this architecture.
        unsafe { execute(state.as_mut_ptr(), &mut context, &compiled) };
        assert_eq!(state[1], EXPECTED);
    }
}

#[test]
fn aarch64_backend_contract() {
    let mut backend = aarch64::CraneliftJitBackend::new(&[]);
    check_metadata(&backend, "cranelift-aarch64");
    let block = fixed_block(&backend);
    let compiled = backend.compile(block).expect("fixed IR block compiles");
    assert!(!compiled.code.is_null());
    #[cfg(target_arch = "aarch64")]
    {
        let mut state = [INPUT, 0u64];
        let mut context = 0u8;
        // SAFETY: `state`/`context` are the test's ABI buffers and `compiled` was
        // produced by the matching backend for this architecture.
        unsafe { execute(state.as_mut_ptr(), &mut context, &compiled) };
        assert_eq!(state[1], EXPECTED);
    }
}

extern "C" fn contract_helper(value: u64) -> u64 {
    value.wrapping_mul(2)
}

fn helper_block<B: TcgHostBackend>(backend: &mut B) -> TcgBlock {
    let helper = rhetsim_tcg::host_backend::HelperSymbol {
        name: "contract_helper",
        params: &[I64],
        returns: &[I64],
        address: contract_helper as *const u8,
    };
    let mut signature = Signature::new(backend.call_conv());
    signature.params.push(AbiParam::new(I64));
    signature.params.push(AbiParam::new(I64));
    let mut function =
        Function::with_name_signature(UserFuncName::testcase("helper_block"), signature);
    let helper_ref = backend.declare_helper(&mut function, helper.name);
    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut function, &mut fb_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);
        let state = builder.block_params(entry)[0];
        let flags = MemFlagsData::new();
        let value = builder.ins().load(I64, flags, state, 0);
        let call = builder.ins().call(helper_ref, &[value]);
        let result = builder.inst_results(call)[0];
        builder.ins().store(flags, result, state, 8);
        builder.ins().return_(&[]);
        builder.finalize(backend.target_config());
    }
    TcgBlock {
        function,
        guest_pc: 0x2000,
        guest_end_pc: 0x2004,
        insn_count: 1,
    }
}

#[test]
fn native_backend_contract_with_helper() {
    let helper = rhetsim_tcg::host_backend::HelperSymbol {
        name: "contract_helper",
        params: &[I64],
        returns: &[I64],
        address: contract_helper as *const u8,
    };
    let mut backend = native_backend(&[helper]);
    let block = helper_block(&mut backend);
    let compiled = backend.compile(block).expect("helper IR block compiles");
    let mut state = [INPUT, 0u64];
    let mut context = 0u8;
    // SAFETY: `state`/`context` are the test's ABI buffers and `compiled` was
    // produced by the matching backend for this architecture.
    unsafe { execute(state.as_mut_ptr(), &mut context, &compiled) };
    assert_eq!(state[1], INPUT * 2);
}

#[test]
fn aarch64_backend_compiles_helper_block() {
    let helper = rhetsim_tcg::host_backend::HelperSymbol {
        name: "contract_helper",
        params: &[I64],
        returns: &[I64],
        address: contract_helper as *const u8,
    };
    let mut backend = aarch64::CraneliftJitBackend::new(&[helper]);
    let block = helper_block(&mut backend);
    let compiled = backend.compile(block).expect("helper IR block compiles");
    assert!(!compiled.code.is_null());
}

#[test]
fn native_backend_compile_failure_returns_none() {
    let mut backend = native_backend(&[]);
    let mut signature = Signature::new(backend.call_conv());
    signature.params.push(AbiParam::new(I64));
    signature.params.push(AbiParam::new(I64));
    let mut function =
        Function::with_name_signature(UserFuncName::testcase("invalid_block"), signature);
    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut function, &mut fb_ctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);
        // Invalid arity: the signature returns nothing, but this returns I64.
        let value = builder.ins().iconst(I64, 1);
        builder.ins().return_(&[value]);
        builder.finalize(backend.target_config());
    }
    let block = TcgBlock {
        function,
        guest_pc: 0x3000,
        guest_end_pc: 0x3004,
        insn_count: 1,
    };
    assert!(
        backend.compile(block).is_none(),
        "malformed IR must fall back instead of panicking"
    );
}
