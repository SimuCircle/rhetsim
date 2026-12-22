//! TcgFrontend contract: a fixed guest block lowers to IR and runs through
//! both host backends; the cross-target backend is compile-checked on the
//! non-matching host and executed when the host matches.

use rhetsim_cpu_arm::frontend::jit::{
    helper_symbols, ArmFrontend, ArmHelperContext, ArmJitState, ArmKey,
};
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::TcgHostBackend;
use rhetsim_tcg::host_backends::{aarch64, x86_64};
use rhetsim_tcg::ir::CompiledBlock;

// MOVZ X1, #41 ; ADD X2, X1, #1
const BLOCK: [u32; 2] = [0xD280_0521, 0x9100_0422];

fn fetch(pc: u64) -> Result<u64, (u64, u64)> {
    match pc {
        0 => Ok(BLOCK[0] as u64),
        4 => Ok(BLOCK[1] as u64),
        8 => Ok(0),
        other => Err((other, 0)),
    }
}

fn translate_and_compile<B: TcgHostBackend>(backend: &mut B) -> (CompiledBlock, (u64, u64, u64)) {
    let mut frontend = ArmFrontend::new();
    let block = frontend
        .translate(backend, ArmKey { pc: 0 }, &fetch)
        .expect("fixed block translates");
    let meta = (block.guest_pc, block.guest_end_pc, block.insn_count);
    let compiled = backend.compile(block).expect("fixed block compiles");
    (compiled, meta)
}

fn no_load(_cpu: *mut u8, _addr: u64, _size: usize, _fault: *mut u64) -> u64 {
    0
}

fn no_store(_cpu: *mut u8, _addr: u64, _size: usize, _value: u64, _fault: *mut u64) -> u64 {
    0
}

fn execute(block: &CompiledBlock) -> (u64, u64) {
    let frontend = ArmFrontend::new();
    let mut state = ArmJitState {
        regs: [0; 31],
        sp: 0,
        pc: 0,
        nzcv: 0,
        daif: 0,
        vbar_el1: 0,
        elr_el1: 0,
        spsr_el1: 0,
        eret_applied: 0,
        exit_reason: 0,
        exit_pc: 0,
        insn_count: 0,
    };
    let mut context = ArmHelperContext::new(std::ptr::null_mut(), no_load, no_store);
    frontend.execute(block, &mut state, &mut context);
    (state.regs[1], state.regs[2])
}

#[test]
fn fixed_arm_block_runs_on_both_backend_targets() {
    let mut x86 = x86_64::CraneliftJitBackend::new(&helper_symbols());
    let (x86_block, x86_meta) = translate_and_compile(&mut x86);
    assert!(!x86_block.code.is_null());
    assert_eq!(x86_meta, (0, 8, 2));
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(execute(&x86_block), (41, 42));
    }

    let mut arm = aarch64::CraneliftJitBackend::new(&helper_symbols());
    let (arm_block, arm_meta) = translate_and_compile(&mut arm);
    assert!(!arm_block.code.is_null());
    assert_eq!(arm_meta, x86_meta);
    #[cfg(target_arch = "aarch64")]
    {
        assert_eq!(execute(&arm_block), (41, 42));
    }
}
