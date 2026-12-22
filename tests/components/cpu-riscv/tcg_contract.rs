//! TcgFrontend contract: a fixed guest block lowers to IR and runs through
//! both host backends; the cross-target backend is compile-checked on the
//! non-matching host and executed when the host matches.

use rhetsim_cpu_riscv::jit::{
    helper_symbols, FastTlbEntry, HelperContext, JitCpuState, RiscvFrontend, TbKey, FAST_TLB_SIZE,
};
use rhetsim_cpu_riscv::RiscvCpuType;
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::TcgHostBackend;
use rhetsim_tcg::host_backends::{aarch64, x86_64};
use rhetsim_tcg::ir::CompiledBlock;

// addi x1, x0, 41 ; addi x2, x1, 1
const BLOCK: [u32; 2] = [0x0290_0093, 0x0010_8113];

fn fetch(pc: u64) -> Result<u64, (u64, u64)> {
    match pc {
        0 => Ok(BLOCK[0] as u64),
        4 => Ok(BLOCK[1] as u64),
        8 => Ok(0),
        other => Err((other, 0)),
    }
}

fn translate_and_compile<B: TcgHostBackend>(backend: &mut B) -> (CompiledBlock, (u64, u64, u64)) {
    let mut frontend = RiscvFrontend::new(RiscvCpuType::Virt);
    let block = frontend
        .translate(backend, TbKey::new(0, 3, 0), &fetch)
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

fn no_cbo(_cpu: *mut u8, _base: u64, _fault: *mut u64) -> u64 {
    0
}

fn execute(block: &CompiledBlock) -> [u64; 32] {
    let frontend = RiscvFrontend::new(RiscvCpuType::Virt);
    let mut fregs = [0u64; 32];
    let mut read_tlb = vec![FastTlbEntry::invalid(); FAST_TLB_SIZE].into_boxed_slice();
    let mut write_tlb = vec![FastTlbEntry::invalid(); FAST_TLB_SIZE].into_boxed_slice();
    let mut state = JitCpuState {
        regs: [0; 32],
        pc: 0,
        exit_reason: 0,
        exit_pc: 0,
        _pad: 0,
        insn_count: 0,
        raw_insn: 0,
        fregs: fregs.as_mut_ptr(),
        fcsr: 0,
        fp_dirty: 0,
        fs: 0,
        reservation_active: 0,
    };
    let mut context = HelperContext::new(std::ptr::null_mut(), no_load, no_store);
    context.read_tlb = read_tlb.as_mut_ptr() as *mut std::ffi::c_void;
    context.write_tlb = write_tlb.as_mut_ptr() as *mut std::ffi::c_void;
    context.cbo_zero_fn = no_cbo;
    frontend.execute(block, &mut state, &mut context);
    state.regs
}

#[test]
fn fixed_riscv_block_runs_on_both_backend_targets() {
    let mut x86 = x86_64::CraneliftJitBackend::new(&helper_symbols());
    let (x86_block, x86_meta) = translate_and_compile(&mut x86);
    assert!(!x86_block.code.is_null());
    assert_eq!(x86_meta, (0, 8, 2));
    #[cfg(target_arch = "x86_64")]
    {
        let regs = execute(&x86_block);
        assert_eq!(regs[1], 41);
        assert_eq!(regs[2], 42);
    }

    let mut arm = aarch64::CraneliftJitBackend::new(&helper_symbols());
    let (arm_block, arm_meta) = translate_and_compile(&mut arm);
    assert!(!arm_block.code.is_null());
    assert_eq!(arm_meta, x86_meta);
    #[cfg(target_arch = "aarch64")]
    {
        let regs = execute(&arm_block);
        assert_eq!(regs[1], 41);
        assert_eq!(regs[2], 42);
    }
}
