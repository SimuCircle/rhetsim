//! Cold FENCE.I and JIT/interpreter parity tests.

use super::*;
use crate::helpers::*;

fn i_type(opcode: u32, rd: u32, funct3: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | opcode
}

fn b_type(opcode: u32, funct3: u32, rs1: u32, rs2: u32, offset: i32) -> u32 {
    let imm = offset as u32;
    ((imm >> 12 & 1) << 31)
        | ((imm >> 5 & 0x3F) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | ((imm >> 1 & 0xF) << 8)
        | ((imm >> 11 & 1) << 7)
        | opcode
}

fn j_type(opcode: u32, rd: u32, offset: i32) -> u32 {
    let imm = offset as u32;
    ((imm >> 20 & 1) << 31)
        | ((imm >> 1 & 0x3FF) << 21)
        | ((imm >> 11 & 1) << 20)
        | ((imm >> 12 & 0xFF) << 12)
        | (rd << 7)
        | opcode
}

/// With the default `hot_threshold=256`: phase 1 makes the target hot
/// (compiled), the host patches it, and phase 2 executes one cold FENCE.I
/// before re-entering the target. The patched code must run afterwards.
#[test]
fn cold_fence_i_invalidates_compiled_code_at_default_threshold() {
    // Phase 1 program:
    // 0x00: li t0, 300
    // 0x04: li a0, 0
    // 0x08: lui t2, 1               (t2 = 0x1000)
    // 0x0C: jal ra, 0x40
    // 0x10: addi t0, t0, -1
    // 0x14: bnez t0, 0x0C
    // 0x18: jal x0, 0x40            (one more verification call)
    // 0x1C: ecall
    // 0x40: addi a0, a0, 1          <- patched to addi a0, a0, 2 by the host
    // 0x44: sw a0, 0(t2)
    // 0x48: jalr x0, ra, 0
    //
    // Phase 2 program (cold, entered once):
    // 0x200: fence.i
    // 0x204: jal ra, 0x40
    // 0x208: ecall
    let mut cpu = cpu_with_ram("cold-fence-i", 65536, 0);
    cpu.set_jit_enabled(true);
    // Default hot_threshold (256) is left untouched.
    let load = |cpu: &mut RiscvCpu, addr: u64, insn: u32| {
        cpu.load_binary(&insn.to_le_bytes(), addr)
            .expect("load binary");
    };
    load(&mut cpu, 0x00, i_type(0x13, 5, 0, 0, 300));
    load(&mut cpu, 0x04, i_type(0x13, 10, 0, 0, 0));
    load(&mut cpu, 0x08, (1 << 12) | (7 << 7) | 0x37); // lui t2, 1
    load(&mut cpu, 0x0C, j_type(0x6F, 1, 0x40 - 0x0C));
    load(&mut cpu, 0x10, i_type(0x13, 5, 0, 5, -1));
    load(&mut cpu, 0x14, b_type(0x63, 1, 5, 0, 0x0C - 0x14));
    load(&mut cpu, 0x18, j_type(0x6F, 1, 0x40 - 0x18)); // jal ra, 0x40
    load(&mut cpu, 0x1C, 0x0000_0073); // ecall
    load(&mut cpu, 0x40, i_type(0x13, 10, 0, 10, 1)); // addi a0, a0, 1
    load(&mut cpu, 0x44, (2 << 12) | (7 << 15) | (10 << 20) | 0x23); // sw a0, 0(t2)
    load(&mut cpu, 0x48, 0x0000_8067); // jalr x0, ra, 0

    cpu.exec(100_000).unwrap();
    assert!(cpu.is_halted(), "phase 1 must halt (pc=0x{:X})", cpu.pc());
    assert_eq!(
        cpu.phys_read(0x1000, 4),
        301,
        "300 loop + 1 verification call"
    );

    // The host patches the compiled target: addi a0, a0, 2.
    load(&mut cpu, 0x40, i_type(0x13, 10, 0, 10, 2));
    // Cold phase: one interpreted FENCE.I, then re-enter the target.
    load(&mut cpu, 0x200, 0x0000_100F); // fence.i
    load(&mut cpu, 0x204, j_type(0x6F, 1, 0x40 - 0x204));
    load(&mut cpu, 0x208, 0x0000_0073); // ecall
    cpu.halted = false;
    cpu.set_pc(0x200);
    cpu.exec(100_000).unwrap();
    assert!(cpu.is_halted(), "phase 2 must halt (pc=0x{:X})", cpu.pc());

    // 303 means the patched (+2) code ran after the cold FENCE.I; 302 would
    // mean the stale compiled block (+1) survived.
    let counter = cpu.phys_read(0x1000, 4);
    assert_eq!(
        counter,
        303,
        "cold FENCE.I must invalidate the compiled target (pc=0x{:X}, a0={})",
        cpu.pc(),
        cpu.reg(10)
    );
}

#[test]
fn jit_fence_i_exit_records_raw_instruction_for_diagnostics() {
    let mut cpu = cpu_with_ram("fence-i-raw", 4096, 0);
    cpu.set_jit_enabled(true);
    cpu.set_jit_hot_threshold(1);
    let fence_i: u32 = 0x0000_100F;
    cpu.load_binary(&fence_i.to_le_bytes(), 0).expect("fence.i");
    cpu.load_binary(&0x0000_0073u32.to_le_bytes(), 4)
        .expect("ecall");
    cpu.set_pc(0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.pc(), 4);
    assert_eq!(cpu.insn_count(), 1);
    assert_eq!(cpu.cur_raw, fence_i);
}

#[test]
fn jit_exec_respects_small_step_budgets() {
    let mut cpu = cpu_with_ram("jit-budget", 8192, 0);
    cpu.set_jit_enabled(true);
    cpu.set_jit_hot_threshold(1);
    for index in 0..16u64 {
        cpu.load_binary(&addi(1, 1, 1).to_le_bytes(), index * 4)
            .expect("load addi");
    }
    cpu.load_binary(&0x0000_0073u32.to_le_bytes(), 16 * 4)
        .expect("load ecall");
    cpu.set_pc(0);

    let mut retired = 0u64;
    for budget in [1u64, 2, 3, 4, 5, 1, 9, 2, 4] {
        let ran = cpu.exec(budget).expect("budgeted exec");
        assert!(
            ran <= budget,
            "exec({budget}) retired {ran} instructions (block overshoot)"
        );
        retired += ran;
    }
    assert_eq!(retired, 17, "all 16 addi + ecall must retire once");
    assert!(cpu.is_halted());
    assert_eq!(cpu.reg(1), 16);
}

fn run_jit_parity_program(insns: &[u32], jit_enabled: bool) -> RiscvCpu {
    run_jit_parity_program_setup(insns, jit_enabled, |_| {})
}

fn run_jit_parity_program_setup(
    insns: &[u32],
    jit_enabled: bool,
    setup: impl FnOnce(&mut RiscvCpu),
) -> RiscvCpu {
    let mut cpu = cpu_with_ram("parity", 8192, 0);
    cpu.set_jit_enabled(jit_enabled);
    // Keep the parity tests exercising compilation.
    cpu.set_jit_hot_threshold(1);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    setup(&mut cpu);
    cpu.exec(100_000).unwrap();
    cpu
}

fn assert_jit_parity(jit_cpu: &RiscvCpu, interp_cpu: &RiscvCpu) {
    for i in 0..32 {
        assert_eq!(jit_cpu.reg(i), interp_cpu.reg(i), "x{i} differs");
        assert_eq!(jit_cpu.fregs[i], interp_cpu.fregs[i], "f{i} differs");
    }
    assert_eq!(jit_cpu.pc(), interp_cpu.pc(), "pc differs");
    assert_eq!(
        jit_cpu.is_halted(),
        interp_cpu.is_halted(),
        "halted differs"
    );
    assert_eq!(
        jit_cpu.csr().mscratch,
        interp_cpu.csr().mscratch,
        "mscratch differs"
    );
    assert_eq!(jit_cpu.csr().mie, interp_cpu.csr().mie, "mie differs");
    assert_eq!(jit_cpu.csr().fcsr, interp_cpu.csr().fcsr, "fcsr differs");
    assert_eq!(
        jit_cpu.csr().mstatus & csr::MSTATUS_FS_MASK,
        interp_cpu.csr().mstatus & csr::MSTATUS_FS_MASK,
        "mstatus.FS differs"
    );
}

fn assert_jit_lowered(cpu: &RiscvCpu) {
    let jit = cpu.jit.as_ref().expect("JIT engine");
    assert_eq!(jit.fallback_count(), 0, "JIT fell back to the interpreter");
    assert!(jit.stats().0 > 0, "JIT compiled no blocks");
}

#[test]
fn jit_interpreter_parity_loop_mem() {
    let insns = [
        0x1000_0113, // addi x2, x0, 0x100
        0x02A0_0193, // addi x3, x0, 42
        0x0031_2023, // sw   x3, 0(x2)
        0x0001_2203, // lw   x4, 0(x2)
        0x3E80_0093, // addi x1, x0, 1000
        0xFFF0_8093, // addi x1, x1, -1
        0xFE00_9EE3, // bne  x1, x0, -4
        0x0012_0293, // addi x5, x4, 1
        0x0000_0073, // ecall
    ];
    let jit_cpu = run_jit_parity_program(&insns, true);
    let interp_cpu = run_jit_parity_program(&insns, false);

    assert_eq!(jit_cpu.reg(1), 0);
    assert_eq!(jit_cpu.reg(2), 0x100);
    assert_eq!(jit_cpu.reg(3), 42);
    assert_eq!(jit_cpu.reg(4), 42);
    assert_eq!(jit_cpu.reg(5), 43);
    assert!(jit_cpu.is_halted());

    let (_, compiles, _) = jit_cpu.jit.as_ref().expect("JIT engine").stats();
    assert!(
        compiles > 0,
        "JIT compiled no blocks; parity test did not exercise JIT"
    );

    assert_jit_parity(&jit_cpu, &interp_cpu);
}

#[test]
fn jit_interpreter_parity_jal() {
    let insns = [
        0x0080_00EF, // jal  x1, +8
        0x0010_0113, // addi x2, x0, 1 (skipped)
        0x0020_0193, // addi x3, x0, 2
        0x0000_0073, // ecall
    ];
    let jit_cpu = run_jit_parity_program(&insns, true);
    let interp_cpu = run_jit_parity_program(&insns, false);

    assert_eq!(jit_cpu.reg(1), 4);
    assert_eq!(jit_cpu.reg(2), 0);
    assert_eq!(jit_cpu.reg(3), 2);

    assert_jit_parity(&jit_cpu, &interp_cpu);
}

#[test]
fn jit_interpreter_parity_csr() {
    let csrrw = (0x340u32 << 20) | (2 << 15) | (1 << 12) | (1 << 7) | 0x73;
    let insns = [
        0x0640_0113, // addi x2, x0, 100
        csrrw,       // csrrw x1, mscratch, x2
        0x0000_0073, // ecall
    ];
    let jit_cpu = run_jit_parity_program(&insns, true);
    let interp_cpu = run_jit_parity_program(&insns, false);

    assert_eq!(jit_cpu.reg(1), 0);
    assert_eq!(jit_cpu.csr().mscratch, 100);

    assert_jit_parity(&jit_cpu, &interp_cpu);
}

#[test]
fn jit_interpreter_parity_fast_csr_whitelist() {
    let insns = [
        0x0020_0113,              // addi x2, x0, 2 (SIE/SSIE bit)
        csr_enc(2, 3, 2, 0x100),  // csrrs x3, sstatus, x2
        csr_enc(3, 4, 2, 0x100),  // csrrc x4, sstatus, x2
        csr_enc(1, 5, 2, 0x104),  // csrrw x5, sie, x2
        csr_enc(2, 6, 0, 0x104),  // csrrs x6, sie, x0 (read only)
        csr_enc(1, 7, 2, 0x304),  // csrrw x7, mie, x2
        csr_enc(2, 8, 0, 0x304),  // csrrs x8, mie, x0
        csr_enc(1, 9, 2, 0x144),  // csrrw x9, sip, x2
        csr_enc(2, 10, 0, 0x144), // csrrs x10, sip, x0
        csr_enc(5, 11, 5, 0x140), // csrrwi x11, sscratch, 5
        csr_enc(6, 12, 0, 0x140), // csrrsi x12, sscratch, 0 (no write)
        csr_enc(7, 13, 1, 0x140), // csrrci x13, sscratch, 1
        csr_enc(2, 14, 0, 0x140), // csrrs x14, sscratch, x0
        0x0000_0073,              // ecall
    ];
    let jit_cpu = run_jit_parity_program(&insns, true);
    let interp_cpu = run_jit_parity_program(&insns, false);

    assert!(jit_cpu.is_halted());
    assert_eq!(jit_cpu.reg(11), 0, "sscratch old value");
    assert_eq!(jit_cpu.reg(12), 5, "csrrsi with uimm=0 must not write");
    assert_eq!(jit_cpu.reg(13), 5, "csrrci read old value");
    assert_eq!(jit_cpu.reg(14), 4, "csrrci cleared bit 0");
    assert_eq!(jit_cpu.csr().sscratch, 4);
    assert_eq!(jit_cpu.csr().mstatus, interp_cpu.csr().mstatus);
    assert_eq!(jit_cpu.csr().mie, interp_cpu.csr().mie);
    assert_eq!(jit_cpu.csr().mip, interp_cpu.csr().mip);

    assert_jit_parity(&jit_cpu, &interp_cpu);
}

#[test]
fn fp_double_arithmetic() {
    let mut cpu = cpu_with(&[
        fp_op(0x01, 0, 3, 1, 2), // FADD.D f3, f1, f2
        fp_op(0x09, 0, 4, 3, 2), // FMUL.D f4, f3, f2
        0x0000_0073,             // ECALL
    ]);
    cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
    cpu.set_fp64(1, 1.5);
    cpu.set_fp64(2, 2.25);
    cpu.exec(10).unwrap();

    assert_eq!(cpu.fp64(3), 3.75);
    assert_eq!(cpu.fp64(4), 8.4375);
    assert_ne!(cpu.csr().mstatus & csr::MSTATUS_FS_MASK, 0);
}

#[test]
fn fp_convert_and_classify() {
    let mut cpu = cpu_with(&[
        0x02A0_0093,             // ADDI x1, x0, 42
        fp_op(0x69, 0, 2, 1, 0), // FCVT.D.W f2, x1
        fp_op(0x71, 1, 3, 2, 0), // FCLASS.D x3, f2
        0x0000_0073,             // ECALL
    ]);
    cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
    cpu.exec(10).unwrap();

    assert_eq!(cpu.fp64(2), 42.0);
    assert_eq!(cpu.reg(3), 1 << 6); // positive normal
}

#[test]
fn fp_fused_multiply_add() {
    let mut cpu = cpu_with(&[
        fp_fma(0x43, 0x01, 3, 1, 2, 4), // FMADD.D f3, f1, f2, f4
        0x0000_0073,
    ]);
    cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
    cpu.set_fp64(1, 2.0);
    cpu.set_fp64(2, 3.0);
    cpu.set_fp64(4, 4.0);
    cpu.exec(10).unwrap();

    assert_eq!(cpu.fp64(3), 10.0);
}

#[test]
fn bitmanip_zba_zbb() {
    let mut cpu = cpu_with(&[
        0x00A0_0093,                   // ADDI x1, x0, 10
        0x0140_0113,                   // ADDI x2, x0, 20
        bm_op(0x33, 0x10, 2, 3, 1, 2), // SH1ADD x3, x1, x2
        bm_op(0x33, 0x20, 7, 4, 1, 2), // ANDN x4, x1, x2
        bm_op(0x33, 0x05, 4, 5, 1, 2), // MIN x5, x1, x2
        bm_imm(0x13, 1, 6, 1, 0x600),  // CLZ x6, x1
        bm_imm(0x13, 5, 7, 1, 0x601),  // RORI x7, x1, 1
        0x0000_0073,                   // ECALL
    ]);
    cpu.exec(20).unwrap();

    assert_eq!(cpu.reg(3), 40);
    assert_eq!(cpu.reg(4), 10);
    assert_eq!(cpu.reg(5), 10);
    assert_eq!(cpu.reg(6), 60);
    assert_eq!(cpu.reg(7), 5);
}

#[test]
fn bitmanip_word_ops() {
    let mut cpu = cpu_with(&[
        bm_op(0x3B, 0x04, 0, 3, 1, 2), // ADD.UW x3, x1, x2
        bm_imm(0x1B, 1, 4, 1, 0x600),  // CLZW x4, x1
        0x0000_0073,
    ]);
    cpu.set_reg(1, 0xFFFF_FFFF_0000_0001);
    cpu.set_reg(2, 2);
    cpu.exec(10).unwrap();

    assert_eq!(cpu.reg(3), 3);
    assert_eq!(cpu.reg(4), 31);
}

#[test]
fn bitmanip_zbc_zbs() {
    let mut cpu = cpu_with(&[
        0x0030_0093,                      // ADDI x1, x0, 3
        0x0050_0113,                      // ADDI x2, x0, 5
        bm_op(0x33, 0x05, 1, 3, 1, 2),    // CLMUL x3, x1, x2
        bm_op(0x33, 0x14, 1, 4, 0, 2),    // BSET x4, x0, x2
        bm_op(0x33, 0x24, 1, 5, 4, 2),    // BCLR x5, x4, x2
        bm_op(0x33, 0x34, 1, 6, 4, 2),    // BINV x6, x4, x2
        bm_op(0x33, 0x24, 5, 7, 4, 2),    // BEXT x7, x4, x2
        bm_imm(0x13, 1, 8, 0, 0x280 | 7), // BSETI x8, x0, 7
        bm_imm(0x13, 5, 9, 8, 0x480 | 7), // BEXTI x9, x8, 7
        0x0000_0073,
    ]);
    cpu.exec(20).unwrap();

    assert_eq!(cpu.reg(3), 0xF); // 0b11 * 0b101 without carries
    assert_eq!(cpu.reg(4), 1 << 5);
    assert_eq!(cpu.reg(5), 0);
    assert_eq!(cpu.reg(6), 0); // BINV toggles the bit set by BSET
    assert_eq!(cpu.reg(7), 1);
    assert_eq!(cpu.reg(8), 1 << 7);
    assert_eq!(cpu.reg(9), 1);
}

#[test]
fn thead_sync_is_a_noop() {
    let mut cpu = cpu_with_type(&[0x0180_000B, 0x0000_0073], RiscvCpuType::C908);
    cpu.exec(10).unwrap();
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 11); // ECALL from M-mode
}

#[test]
fn thead_instructions_trap_without_profile() {
    let mut cpu = cpu_with(&[0x0180_000B]);
    cpu.exec(4).unwrap();
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 2);
}

#[test]
fn compressed_instruction_traps_without_c_extension() {
    let mut cpu = cpu_with_ram_type("test", 4096, 0, RiscvCpuType::RhetSimRv64Ima);
    cpu.load_binary(&0x0001u16.to_le_bytes(), 0)
        .expect("load binary"); // C.NOP
    cpu.set_pc(0);
    cpu.set_jit_enabled(false);
    cpu.exec(1).unwrap();

    assert_eq!(cpu.csr().mcause, 2); // illegal instruction
    assert_eq!(cpu.csr().misa & (1 << 2), 0); // C is not advertised
}

#[test]
fn compressed_fp_load_store_execute() {
    let mut cpu = cpu_with_ram_type("test", 4096, 0, RiscvCpuType::Virt);
    cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
    cpu.set_fp64(8, -42.5);

    // addi x9, x0, 0x100 ; c.fsd f8, 0(x9) ; c.fld f9, 0(x9) ; ecall
    let insns: [u8; 12] = [
        0x93, 0x04, 0x00, 0x10, // addi x9, x0, 0x100
        0x80, 0xA0, // c.fsd f8, 0(x9)
        0x84, 0x20, // c.fld f9, 0(x9)
        0x73, 0x00, 0x00, 0x00, // ecall
    ];
    cpu.load_binary(&insns, 0).expect("load binary");
    cpu.set_pc(0);
    cpu.set_jit_enabled(false);
    cpu.exec(10).unwrap();

    assert_eq!(cpu.fp64(9), -42.5);
}

#[test]
fn compressed_fp_load_store_sp_execute() {
    let mut cpu = cpu_with_ram_type("test", 4096, 0, RiscvCpuType::Virt);
    cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
    cpu.set_reg(2, 0x200); // sp
    cpu.set_fp64(8, 3.25);

    // c.fsdsp f8, 0(sp) ; c.fldsp f9, 0(sp) ; ecall
    let insns: [u8; 8] = [
        0x22, 0xA0, // c.fsdsp f8, 0(sp)
        0x82, 0x24, // c.fldsp f9, 0(sp)
        0x73, 0x00, 0x00, 0x00, // ecall
    ];
    cpu.load_binary(&insns, 0).expect("load binary");
    cpu.set_pc(0);
    cpu.set_jit_enabled(false);
    cpu.exec(10).unwrap();

    assert_eq!(cpu.fp64(9), 3.25);
}

fn fp_load(funct3: u32, rd: u32, rs1: u32, offset: i32) -> u32 {
    ((offset as u32) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x07
}

fn fp_store(funct3: u32, rs1: u32, rs2: u32, offset: i32) -> u32 {
    let off = offset as u32;
    ((off >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | ((off & 0x1F) << 7) | 0x27
}

fn cbo(op: u32, rs1: u32) -> u32 {
    (op << 20) | (rs1 << 15) | (2 << 12) | 0x0F
}

#[test]
fn jit_interpreter_parity_fp_arith() {
    let insns = [
        fp_op(0x01, 0, 3, 1, 2),    // fadd.d f3, f1, f2
        fp_op(0x05, 0, 4, 3, 2),    // fsub.d f4, f3, f2
        fp_op(0x09, 0, 5, 4, 2),    // fmul.d f5, f4, f2
        fp_op(0x0D, 0, 6, 5, 2),    // fdiv.d f6, f5, f2
        fp_op(0x0D, 0, 7, 6, 0),    // fdiv.d f7, f6, f0 (DZ)
        fp_op(0x0D, 0, 26, 0, 0),   // fdiv.d f26, f0, f0 (NV)
        fp_op(0x2D, 0, 8, 6, 0),    // fsqrt.d f8, f6
        fp_op(0x2D, 0, 28, 27, 0),  // fsqrt.d f28, f27 (negative, NV)
        fp_op(0x15, 1, 9, 1, 2),    // fmax.d f9, f1, f2
        fp_op(0x15, 0, 10, 1, 2),   // fmin.d f10, f1, f2
        fp_op(0x15, 1, 21, 21, 22), // fmax.d f21, NaN, NaN
        fp_op(0x15, 0, 25, 23, 24), // fmin.d f25, 1.0, NaN
        fp_op(0x11, 0, 11, 1, 2),   // fsgnj.d f11, f1, f2
        fp_op(0x11, 1, 12, 1, 2),   // fsgnjn.d f12, f1, f2
        fp_op(0x11, 2, 13, 1, 2),   // fsgnjx.d f13, f1, f2
        fp_op(0x51, 2, 14, 1, 2),   // feq.d x14, f1, f2
        fp_op(0x51, 1, 15, 1, 2),   // flt.d x15, f1, f2
        fp_op(0x51, 0, 16, 1, 2),   // fle.d x16, f1, f2
        fp_op(0x21, 0, 19, 18, 0),  // fcvt.d.s f19, f18
        fp_op(0x20, 0, 20, 19, 1),  // fcvt.s.d f20, f19
        0x0000_0073,                // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.set_fp64(1, 1.5);
        cpu.set_fp64(2, 2.75);
        cpu.set_fp64(21, f64::NAN);
        cpu.set_fp64(22, f64::NAN);
        cpu.set_fp64(23, 1.0);
        cpu.set_fp64(24, f64::NAN);
        cpu.set_fp64(27, -4.0);
        cpu.set_fp32(18, -2.5);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    assert_eq!(jit_cpu.fp64(3), 4.25);
    assert_eq!(jit_cpu.fp64(9), 2.75);
    assert_eq!(jit_cpu.fp64(10), 1.5);
    assert_eq!(jit_cpu.reg(14), 0);
    assert_eq!(jit_cpu.reg(15), 1);
    assert_eq!(jit_cpu.reg(16), 1);
    assert_eq!(jit_cpu.fp64(19), -2.5);
    assert_eq!(jit_cpu.fp32(20), -2.5);
    assert_eq!(jit_cpu.fp64(21).to_bits(), 0x7FF8_0000_0000_0000);
    assert_eq!(jit_cpu.fp64(25), 1.0);
    assert!(jit_cpu.fp64(7).is_infinite());
    assert!(jit_cpu.fp64(26).is_nan());
    assert!(jit_cpu.fp64(28).is_nan());
    assert_ne!(jit_cpu.csr().fcsr & (1 << 3), 0, "DZ flag missing");
    assert_ne!(jit_cpu.csr().fcsr & (1 << 4), 0, "NV flag missing");
}

#[test]
fn interpreter_fsqrt_reports_inexact_not_reordered() {
    let insns = [
        fp_op(0x2D, 0, 3, 1, 0), // fsqrt.d f3, f1
        fp_op(0x2C, 0, 4, 5, 0), // fsqrt.s f4, f5
        0x0000_0073,             // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.set_fp64(1, 1.5);
        cpu.set_fp32(5, 1.5);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_ne!(jit_cpu.csr().fcsr & 1, 0, "JIT fsqrt NX missing");
    assert_ne!(interp_cpu.csr().fcsr & 1, 0, "interpreter fsqrt NX missing");
    assert_eq!(jit_cpu.csr().fcsr, interp_cpu.csr().fcsr);
    assert_eq!(jit_cpu.fp64(3), 1.5f64.sqrt());
    assert_eq!(jit_cpu.fp32(4), 1.5f32.sqrt());
    assert_eq!(interp_cpu.fp64(3), 1.5f64.sqrt());
    assert_eq!(interp_cpu.fp32(4), 1.5f32.sqrt());
}

#[test]
fn jit_interpreter_parity_fp_convert() {
    let insns = [
        0xFF60_0093,               // addi x1, x0, -10
        fp_op(0x69, 0, 2, 1, 0),   // fcvt.d.w f2, x1
        fp_op(0x68, 0, 3, 1, 0),   // fcvt.s.w f3, x1
        fp_op(0x61, 0, 4, 2, 0),   // fcvt.w.d x4, f2
        fp_op(0x61, 0, 5, 2, 1),   // fcvt.wu.d x5, f2
        fp_op(0x61, 0, 6, 2, 2),   // fcvt.l.d x6, f2
        fp_op(0x61, 0, 7, 2, 3),   // fcvt.lu.d x7, f2
        fp_op(0x71, 0, 8, 2, 0),   // fmv.x.d x8, f2
        fp_op(0x71, 1, 9, 2, 0),   // fclass.d x9, f2
        fp_op(0x79, 0, 10, 8, 0),  // fmv.d.x f10, x8
        fp_op(0x70, 1, 11, 3, 0),  // fclass.s x11, f3
        fp_op(0x70, 0, 12, 3, 0),  // fmv.x.w x12, f3
        fp_op(0x78, 0, 13, 1, 0),  // fmv.w.x f13, x1
        fp_op(0x61, 0, 14, 21, 0), // fcvt.w.d x14, f21 (NaN)
        fp_op(0x71, 1, 15, 21, 0), // fclass.d x15, f21
        fp_op(0x61, 0, 16, 20, 0), // fcvt.w.d 3e9 (saturate)
        fp_op(0x61, 0, 17, 20, 1), // fcvt.wu.d 3e9 (saturate)
        fp_op(0x61, 0, 18, 23, 2), // fcvt.l.d 1e300 (saturate)
        fp_op(0x61, 0, 19, 23, 3), // fcvt.lu.d 1e300 (saturate)
        fp_op(0x61, 0, 24, 22, 1), // fcvt.wu.d 5e9 (saturate)
        0x0000_0073,               // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.set_fp64(21, f64::NAN);
        cpu.set_fp64(20, 3.0e9);
        cpu.set_fp64(22, 5.0e9);
        cpu.set_fp64(23, 1.0e300);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    assert_eq!(jit_cpu.fp64(2), -10.0);
    assert_eq!(jit_cpu.fp32(3), -10.0);
    assert_eq!(jit_cpu.reg(4) as i64, -10);
    assert_eq!(jit_cpu.reg(5), 0);
    assert_eq!(jit_cpu.reg(6) as i64, -10);
    assert_eq!(jit_cpu.reg(7), 0);
    assert_eq!(jit_cpu.reg(8), (-10.0f64).to_bits());
    assert_eq!(jit_cpu.reg(9), 1 << 1); // negative normal
    assert_eq!(jit_cpu.fp64(10).to_bits(), (-10.0f64).to_bits());
    assert_eq!(jit_cpu.reg(11), 1 << 1);
    assert_eq!(jit_cpu.reg(12), 0xFFFF_FFFF_C120_0000);
    assert_eq!(jit_cpu.fregs[13], 0xFFFF_FFFF_FFFF_FFF6);
    assert_eq!(jit_cpu.reg(14), i32::MAX as u64);
    assert_eq!(jit_cpu.reg(15), 1 << 9); // quiet NaN
    assert_eq!(jit_cpu.reg(16), i32::MAX as u64);
    assert_eq!(jit_cpu.reg(17), 0xFFFF_FFFF_B2D0_5E00);
    assert_eq!(jit_cpu.reg(18), i64::MAX as u64);
    assert_eq!(jit_cpu.reg(19), u64::MAX);
    assert_eq!(jit_cpu.reg(24), u64::MAX);
    assert_ne!(jit_cpu.csr().fcsr & (1 << 4), 0, "NV flag missing");
}

#[test]
fn negative_load_offset() {
    // ld a5, -1970(a5); ecall
    let mut cpu = cpu_with(&[0x84E7_B783, 0x0000_0073]);
    cpu.load_binary(&0x1122_3344_5566_7788u64.to_le_bytes(), 0x100)
        .expect("load binary");
    cpu.set_reg(15, 0x8000_0000 + 0x100 + 1970);
    cpu.set_pc(0x8000_0000);
    cpu.set_jit_enabled(false);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(15), 0x1122_3344_5566_7788);
}

#[test]
fn jit_interpreter_parity_fp_mem() {
    let insns = [
        0x1000_0093,           // addi x1, x0, 0x100
        fp_store(3, 1, 2, 0),  // fsd f2, 0(x1)
        fp_load(3, 3, 1, 0),   // fld f3, 0(x1)
        fp_store(2, 1, 5, 8),  // fsw f5, 8(x1)
        fp_load(2, 4, 1, 8),   // flw f4, 8(x1)
        fp_store(3, 1, 6, 16), // fsd f6, 16(x1)
        fp_load(3, 7, 1, 16),  // fld f7, 16(x1)
        0x0000_B203,           // ld x4, 0(x1)
        0x0080_B183,           // ld x3, 8(x1)
        0x0000_0073,           // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.set_fp64(2, -123.456);
        cpu.set_fp32(5, 3.5);
        cpu.set_fp64(6, 1.0e300);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    assert_eq!(jit_cpu.fp64(3), -123.456);
    assert_eq!(jit_cpu.fp32(4), 3.5);
    assert_eq!(jit_cpu.fp64(7), 1.0e300);
    assert_eq!(jit_cpu.reg(4), (-123.456f64).to_bits());
    assert_eq!(jit_cpu.reg(3) as u32, 3.5f32.to_bits());
}

#[test]
fn jit_interpreter_parity_fp_fma() {
    let insns = [
        fp_fma(0x43, 0x01, 3, 1, 2, 4),    // fmadd.d
        fp_fma(0x47, 0x01, 5, 1, 2, 4),    // fmsub.d
        fp_fma(0x4B, 0x01, 6, 1, 2, 4),    // fnmsub.d
        fp_fma(0x4F, 0x01, 7, 1, 2, 4),    // fnmadd.d
        fp_fma(0x43, 0x00, 8, 11, 12, 14), // fmadd.s
        0x0000_0073,                       // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.set_fp64(1, 2.0);
        cpu.set_fp64(2, 3.0);
        cpu.set_fp64(4, 4.0);
        cpu.set_fp32(11, 2.0);
        cpu.set_fp32(12, 3.0);
        cpu.set_fp32(14, 4.0);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    assert_eq!(jit_cpu.fp64(3), 10.0);
    assert_eq!(jit_cpu.fp64(5), 2.0);
    assert_eq!(jit_cpu.fp64(6), -2.0);
    assert_eq!(jit_cpu.fp64(7), -10.0);
    assert_eq!(jit_cpu.fp32(8), 10.0);
}

#[test]
fn jit_interpreter_parity_bitmanip() {
    let insns = [
        bm_op(0x33, 0x10, 2, 10, 1, 2), // sh1add
        bm_op(0x33, 0x10, 4, 11, 1, 2), // sh2add
        bm_op(0x33, 0x10, 6, 12, 1, 2), // sh3add
        bm_op(0x33, 0x20, 4, 13, 1, 2), // xnor
        bm_op(0x33, 0x20, 6, 14, 1, 2), // orn
        bm_op(0x33, 0x20, 7, 15, 1, 2), // andn
        bm_op(0x33, 0x05, 4, 16, 1, 2), // min
        bm_op(0x33, 0x05, 5, 17, 1, 2), // minu
        bm_op(0x33, 0x05, 6, 18, 1, 2), // max
        bm_op(0x33, 0x05, 7, 19, 1, 2), // maxu
        bm_op(0x33, 0x14, 1, 20, 1, 2), // bset
        bm_op(0x33, 0x24, 1, 21, 1, 2), // bclr
        bm_op(0x33, 0x24, 5, 22, 1, 2), // bext
        bm_op(0x33, 0x34, 1, 23, 1, 2), // binv
        bm_op(0x33, 0x30, 1, 24, 1, 2), // rol
        bm_op(0x33, 0x30, 5, 25, 1, 2), // ror
        bm_op(0x33, 0x05, 1, 26, 1, 2), // clmul
        bm_op(0x33, 0x05, 2, 27, 1, 2), // clmulr
        bm_op(0x33, 0x05, 3, 28, 1, 2), // clmulh
        bm_op(0x3B, 0x04, 0, 29, 1, 2), // add.uw
        bm_op(0x3B, 0x04, 4, 30, 1, 2), // zext.h
        bm_op(0x3B, 0x10, 2, 31, 1, 2), // sh1add.uw
        bm_op(0x3B, 0x30, 1, 5, 1, 3),  // rolw
        bm_op(0x3B, 0x30, 5, 6, 1, 3),  // rorw
        bm_imm(0x13, 1, 7, 1, 0x600),   // clz
        bm_imm(0x13, 1, 8, 1, 0x601),   // ctz
        bm_imm(0x13, 1, 9, 1, 0x602),   // cpop
        bm_imm(0x13, 1, 10, 1, 0x604),  // sext.b
        bm_imm(0x13, 1, 11, 1, 0x605),  // sext.h
        bm_imm(0x13, 5, 12, 1, 0x6B8),  // rev8
        bm_imm(0x13, 5, 13, 1, 0x287),  // orc.b
        bm_imm(0x13, 5, 14, 1, 0x603),  // rori 3
        bm_imm(0x13, 5, 15, 1, 0x485),  // bexti 5
        bm_imm(0x13, 1, 16, 1, 0x282),  // bseti 2
        bm_imm(0x13, 1, 17, 1, 0x485),  // bclri 5
        bm_imm(0x13, 1, 18, 1, 0x683),  // binvi 3
        bm_imm(0x1B, 1, 19, 4, 0x600),  // clzw
        bm_imm(0x1B, 1, 20, 4, 0x601),  // ctzw
        bm_imm(0x1B, 1, 21, 4, 0x602),  // cpopw
        bm_imm(0x1B, 5, 22, 4, 0x603),  // roriw 3
        bm_imm(0x1B, 1, 23, 4, 0x087),  // slli.uw 7
        0x0000_0073,                    // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.set_reg(1, 0x0123_4567_89AB_CDEF);
        cpu.set_reg(2, 0xF0F0_0F0F_AAAA_5555);
        cpu.set_reg(3, 37);
        cpu.set_reg(4, 1);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    let a = 0x0123_4567_89AB_CDEFu64;
    let b = 0xF0F0_0F0F_AAAA_5555u64;
    assert_eq!(jit_cpu.reg(24), a.rotate_left((b & 63) as u32));
    assert_eq!(jit_cpu.reg(25), a.rotate_right((b & 63) as u32));
    let (lo, hi) = RiscvCpu::clmul(a, b);
    assert_eq!(jit_cpu.reg(26), lo);
    assert_eq!(jit_cpu.reg(27), (lo >> 63) | (hi << 1));
    assert_eq!(jit_cpu.reg(28), hi);
    assert_eq!(jit_cpu.reg(12), a.swap_bytes());
    assert_eq!(jit_cpu.reg(19), 31); // clzw 1
    assert_eq!(jit_cpu.reg(20), 0); // ctzw 1
    assert_eq!(jit_cpu.reg(21), 1); // cpopw 1
    assert_eq!(jit_cpu.reg(22), 0x2000_0000); // roriw 3
    assert_eq!(jit_cpu.reg(23), 0x80); // slli.uw 7
    assert_eq!(jit_cpu.reg(29), (a as u32 as u64).wrapping_add(b));
    assert_eq!(jit_cpu.reg(30), a & 0xFFFF);
    assert_eq!(
        jit_cpu.reg(31),
        (a as u32 as u64).wrapping_shl(1).wrapping_add(b)
    );
}

#[test]
fn jit_interpreter_parity_div_overflow() {
    let rtype = |opcode: u32, f3: u32, rd: u32, rs1: u32, rs2: u32| {
        (0x01u32 << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | opcode
    };
    let insns = [
        rtype(0x33, 4, 3, 1, 2), // div   x3, x1, x2  (MIN / -1)
        rtype(0x33, 6, 4, 1, 2), // rem   x4, x1, x2
        rtype(0x3B, 4, 5, 9, 2), // divw  x5, x9, x2  (MIN32 / -1)
        rtype(0x3B, 6, 6, 9, 2), // remw  x6, x9, x2
        rtype(0x33, 4, 7, 1, 0), // div   x7, x1, x0  (divide by zero)
        rtype(0x33, 6, 8, 1, 0), // rem   x8, x1, x0
        0x0000_0073,             // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.set_reg(1, i64::MIN as u64);
        cpu.set_reg(2, u64::MAX); // -1
        cpu.set_reg(9, 0xFFFF_FFFF_8000_0000); // i32::MIN, zero-extended
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    assert_eq!(jit_cpu.reg(3), i64::MIN as u64);
    assert_eq!(jit_cpu.reg(4), 0);
    assert_eq!(jit_cpu.reg(5), 0xFFFF_FFFF_8000_0000);
    assert_eq!(jit_cpu.reg(6), 0);
    assert_eq!(jit_cpu.reg(7), u64::MAX);
    assert_eq!(jit_cpu.reg(8), i64::MIN as u64);
}

#[test]
fn jit_interpreter_parity_minstret_write() {
    let insns = [
        (0xB02u32 << 20) | (5 << 12) | 0x73, // csrwi minstret, 0
        (0xB02u32 << 20) | (2 << 12) | (10 << 7) | 0x73, // csrr a0, minstret
        0x0000_0073,                         // ecall
    ];
    let jit_cpu = run_jit_parity_program(&insns, true);
    let interp_cpu = run_jit_parity_program(&insns, false);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);
    assert_eq!(
        jit_cpu.reg(10),
        0,
        "minstret write must suppress its own increment"
    );
    assert_eq!(interp_cpu.reg(10), 0);
}

#[test]
fn jit_interpreter_parity_cbo() {
    let insns = [
        0x1000_0093, // addi x1, x0, 0x100
        0x05A0_0113, // addi x2, x0, 0x5A
        0x0020_B023, // sd x2, 0(x1)
        cbo(4, 1),   // cbo.zero x1
        0x0000_B183, // ld x3, 0(x1)
        0x0380_B203, // ld x4, 56(x1)
        cbo(1, 1),   // cbo.clean (no-op)
        cbo(2, 1),   // cbo.flush (no-op)
        cbo(0, 1),   // cbo.inval (no-op)
        0x0000_0073, // ecall
    ];
    let jit_cpu = run_jit_parity_program(&insns, true);
    let interp_cpu = run_jit_parity_program(&insns, false);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);

    assert_eq!(jit_cpu.reg(3), 0);
    assert_eq!(jit_cpu.reg(4), 0);
}

fn fp_op(funct7: u32, funct3: u32, rd: u32, rs1: u32, rs2: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x53
}

fn fp_fma(opcode: u32, funct7: u32, rd: u32, rs1: u32, rs2: u32, rs3: u32) -> u32 {
    (rs3 << 27) | (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (rd << 7) | opcode
}

fn bm_op(opcode: u32, funct7: u32, funct3: u32, rd: u32, rs1: u32, rs2: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | opcode
}

fn bm_imm(opcode: u32, funct3: u32, rd: u32, rs1: u32, funct12: u32) -> u32 {
    (funct12 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | opcode
}

fn r_enc(opcode: u32, funct3: u32, funct7: u32, rd: u32, rs1: u32, rs2: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | opcode
}

fn csr_enc(funct3: u32, rd: u32, rs1: u32, csr: u32) -> u32 {
    (csr << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x73
}

fn run_program_at(
    id: &str,
    cpu_type: RiscvCpuType,
    mem_size: usize,
    base: u64,
    insns: &[u32],
    jit: bool,
) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type(id, mem_size, base, cpu_type);
    cpu.set_jit_enabled(jit);
    cpu.set_jit_hot_threshold(1);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(base);
    cpu.exec(100).unwrap();
    cpu
}

#[test]
fn reserved_encodings_trap_identically_in_jit_and_interpreter() {
    let reserved = [
        r_enc(0x33, 0, 0x7F, 5, 1, 2),
        (0x01 << 25) | (1 << 12) | (5 << 7) | 0x1B,
        r_enc(0x3B, 2, 0, 5, 1, 2),
        (0x05 << 27) | (2 << 20) | (1 << 15) | (2 << 12) | (5 << 7) | 0x2F,
        (0x340 << 20) | (4 << 12) | (5 << 7) | 0x73,
        (3 << 12) | (5 << 7) | 0x0F,
        (1 << 12) | (5 << 7) | 0x67,
        (2 << 12) | 0x63,
        (7 << 12) | (5 << 7) | 0x03,
        (4 << 12) | 0x23,
        // Reserved fields in SYSTEM and FENCE/CBO encodings.
        (1 << 15) | 0x73,                                    // ECALL with rs1 != 0
        (0x001 << 20) | (1 << 7) | 0x73,                     // EBREAK with rd != 0
        (0x102 << 20) | (1 << 7) | 0x73,                     // SRET with rd != 0
        (0x302 << 20) | (1 << 15) | 0x73,                    // MRET with rs1 != 0
        (0x105 << 20) | (1 << 7) | 0x73,                     // WFI with rd != 0
        (0x180 << 20) | (1 << 15) | 0x73,                    // SFENCE.W.INVAL rs1 != 0
        (0x1A0 << 20) | (1 << 7) | 0x73,                     // SFENCE.INVAL.IR rd != 0
        (0x09 << 25) | (1 << 7) | 0x73,                      // SFENCE.VMA rd != 0
        0x0FF0_000F | (1 << 7),                              // FENCE rd != 0
        0x0FF0_000F | (1 << 15),                             // FENCE rs1 != 0
        (1u32 << 28) | (0xF << 24) | (0xF << 20) | 0x0F,     // FENCE reserved fm
        (8u32 << 28) | (1 << 24) | (3 << 20) | 0x0F,         // FENCE.TSO bad pred
        (1 << 20) | (1 << 12) | 0x0F,                        // FENCE.I imm != 0
        (1 << 15) | (1 << 12) | 0x0F,                        // FENCE.I rs1 != 0
        (1 << 7) | (1 << 12) | 0x0F,                         // FENCE.I rd != 0
        (3 << 20) | (2 << 15) | (2 << 12) | 0x0F,            // CBO reserved op
        (0x10 << 20) | (2 << 15) | (2 << 12) | 0x0F,         // CBO reserved upper bits
        (4 << 20) | (2 << 15) | (2 << 12) | (1 << 7) | 0x0F, // CBO rd != 0
    ];
    for raw in reserved {
        let interp = run_program_at("invalid", RiscvCpuType::Virt, 0x1000, 0x1000, &[raw], false);
        let jit = run_program_at(
            "invalid-jit",
            RiscvCpuType::Virt,
            0x1000,
            0x1000,
            &[raw],
            true,
        );
        for cpu in [&interp, &jit] {
            assert!(cpu.is_halted(), "{raw:#010x}");
            assert_eq!(cpu.csr().mcause, 2, "{raw:#010x}");
            assert_eq!(cpu.csr().mtval, u64::from(raw), "{raw:#010x}");
            assert_eq!(cpu.pc(), 0x1000, "{raw:#010x}");
            assert_eq!(cpu.reg(5), 0, "rd must not be written for {raw:#010x}");
        }
    }
}

#[test]
fn bus_errors_become_guest_access_faults() {
    // DRAM is mapped at 0x1000..0x2000; 0x2000 is unmapped.
    let load_prog = vec![
        (2 << 12) | (2 << 7) | 0x37, // lui x2, 2 -> 0x2000
        i_type(0x03, 1, 2, 2, 0),    // lw x1, 0(x2)
    ];
    let store_prog = vec![
        (2 << 12) | (2 << 7) | 0x37,              // lui x2, 2 -> 0x2000
        (2 << 12) | (2 << 15) | (1 << 20) | 0x23, // sw x1, 0(x2)
    ];
    let amo_prog = vec![
        (2 << 12) | (2 << 7) | 0x37, // lui x2, 2 -> 0x2000
        (2 << 12) | (2 << 15) | (1 << 20) | (3 << 7) | 0x2F, // amoadd.w x3, x1, (x2)
    ];

    for (name, prog, cause) in [
        ("load", load_prog, 5u64),
        ("store", store_prog, 7u64),
        ("amo", amo_prog, 7u64),
    ] {
        for jit in [false, true] {
            let cpu = run_program_at(
                &format!("bus-{name}-{jit}"),
                RiscvCpuType::Virt,
                0x1000,
                0x1000,
                &prog,
                jit,
            );
            assert!(cpu.is_halted(), "{name} jit={jit}");
            assert_eq!(cpu.csr().mcause, cause, "{name} jit={jit}");
            assert_eq!(cpu.csr().mtval, 0x2000, "{name} jit={jit}");
            assert_eq!(cpu.reg(1), 0, "{name} jit={jit}");
        }
    }

    // Instruction fetch from unmapped memory is an instruction access fault.
    for jit in [false, true] {
        let mut cpu = cpu_with_ram_type("bus-fetch", 0x1000, 0x1000, RiscvCpuType::Virt);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.set_pc(0x2000);
        cpu.exec(10).unwrap();
        assert!(cpu.is_halted());
        assert_eq!(cpu.csr().mcause, 1, "jit={jit}");
        assert_eq!(cpu.csr().mtval, 0x2000, "jit={jit}");
    }
}

#[test]
fn page_table_walk_bus_error_becomes_access_fault() {
    for jit in [false, true] {
        let mut cpu = cpu_with_ram_type("walk-fault", 0x1000, 0x1000, RiscvCpuType::Virt);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
        cpu.csr_mut().pmpcfg[0] = 0x1F;
        // Root page table at PPN 3 (0x3000), which is unmapped.
        cpu.csr_mut().satp = (8u64 << 60) | 3;
        cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | (1 << 11);
        let insns = [
            (4 << 12) | (2 << 7) | 0x37, // lui x2, 4 -> VA 0x4000
            i_type(0x03, 1, 2, 2, 0),    // lw x1, 0(x2)
        ];
        for (i, insn) in insns.iter().enumerate() {
            cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
                .unwrap();
        }
        cpu.set_pc(0x1000);
        cpu.exec(100).unwrap();
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().mcause, 5, "jit={jit}");
        assert_eq!(cpu.csr().mtval, 0x4000, "jit={jit}");
    }
}

#[test]
fn fp_and_cbo_instructions_are_gated_by_profile() {
    for jit in [false, true] {
        let fadd = fp_op(0x01, 0, 3, 1, 2); // fadd.d f3, f1, f2
        let cpu = run_program_at(
            &format!("ima-fp-{jit}"),
            RiscvCpuType::RhetSimRv64Ima,
            0x1000,
            0x1000,
            &[fadd],
            jit,
        );
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().mcause, 2, "jit={jit}");
        assert_eq!(cpu.csr().mtval, u64::from(fadd));
    }

    // The fixture profile has neither FP nor CBO: even with FS enabled, both
    // FP and CBO trap as illegal instructions.
    for insn in [fp_op(0x01, 0, 3, 1, 2), cbo(4, 2), cbo(0, 2)] {
        let mut cpu = cpu_with_ram_type("ima-gate", 0x1000, 0x1000, RiscvCpuType::RhetSimRv64Ima);
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.load_binary(&insn.to_le_bytes(), 0).unwrap();
        cpu.set_pc(0x1000);
        cpu.set_jit_enabled(false);
        cpu.exec(10).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "{insn:#010x}");
        assert_eq!(cpu.csr().mtval, u64::from(insn));
    }
}

#[test]
fn unmapped_csr_instructions_trap() {
    let read_unknown = csr_enc(2, 1, 0, 0x7C0); // csrrs x1, 0x7c0, x0
    for jit in [false, true] {
        let cpu = run_program_at(
            &format!("csr-unmapped-{jit}"),
            RiscvCpuType::Virt,
            0x1000,
            0x1000,
            &[read_unknown],
            jit,
        );
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().mcause, 2, "jit={jit}");
        assert_eq!(cpu.csr().mtval, u64::from(read_unknown));
        assert_eq!(cpu.reg(1), 0);
    }
}

#[test]
fn misa_warl_write_updates_extension_gates() {
    let addi_x2 = i_type(0x13, 2, 0, 0, 4); // addi x2, x0, 4
    let csrrc_misa = csr_enc(3, 0, 2, 0x301); // csrrc x0, misa, x2
    for jit in [false, true] {
        let mut cpu = cpu_with_ram_type(
            &format!("misa-warl-{jit}"),
            0x1000,
            0x1000,
            RiscvCpuType::Virt,
        );
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        let mut image = Vec::new();
        image.extend_from_slice(&addi_x2.to_le_bytes());
        image.extend_from_slice(&csrrc_misa.to_le_bytes());
        image.extend_from_slice(&0x0001u16.to_le_bytes()); // C.NOP
        cpu.load_binary(&image, 0).unwrap();
        cpu.set_pc(0x1000);
        cpu.exec(100).unwrap();
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().misa & (1 << 2), 0, "jit={jit}");
        assert_eq!(cpu.csr().mcause, 2, "jit={jit}");
        assert_eq!(cpu.csr().mtval, 1, "jit={jit}");
    }
}

#[test]
fn counter_csrs_respect_mcounteren_and_scounteren() {
    let read_cycle = csr_enc(2, 1, 0, 0xC00);
    let ecall: u32 = 0x0000_0073;
    for jit in [false, true] {
        // S-mode with mcounteren.CY=0 traps.
        let mut cpu = cpu_with_ram_type("counter-denied", 0x1000, 0x1000, RiscvCpuType::Virt);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
        cpu.csr_mut().pmpcfg[0] = 0x1F;
        cpu.load_binary(&read_cycle.to_le_bytes(), 0).unwrap();
        cpu.set_pc(0x1000);
        cpu.set_priv_mode(csr::PRV_S);
        cpu.exec(10).unwrap();
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().mcause, 2, "jit={jit}");
        assert_eq!(cpu.csr().mtval, u64::from(read_cycle), "jit={jit}");

        // S-mode with mcounteren.CY=1 reads cycle normally.
        let mut cpu = cpu_with_ram_type("counter-allowed", 0x1000, 0x1000, RiscvCpuType::Virt);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
        cpu.csr_mut().pmpcfg[0] = 0x1F;
        cpu.csr_mut().mcounteren = 1;
        let mut image = Vec::new();
        image.extend_from_slice(&read_cycle.to_le_bytes());
        image.extend_from_slice(&ecall.to_le_bytes());
        cpu.load_binary(&image, 0).unwrap();
        cpu.set_pc(0x1000);
        cpu.set_priv_mode(csr::PRV_S);
        cpu.exec(10).unwrap();
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().mcause, 9, "ECALL from S-mode, jit={jit}");

        // U-mode additionally requires scounteren.
        let mut cpu = cpu_with_ram_type("counter-u", 0x1000, 0x1000, RiscvCpuType::Virt);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
        cpu.csr_mut().pmpcfg[0] = 0x1F;
        cpu.csr_mut().mcounteren = 1;
        cpu.load_binary(&read_cycle.to_le_bytes(), 0).unwrap();
        cpu.set_pc(0x1000);
        cpu.set_priv_mode(csr::PRV_U);
        cpu.exec(10).unwrap();
        assert!(cpu.is_halted(), "jit={jit}");
        assert_eq!(cpu.csr().mcause, 2, "jit={jit}");

        cpu.csr_mut().scounteren = 1;
        cpu.halted = false;
        cpu.set_pc(0x1000);
        let mut image = Vec::new();
        image.extend_from_slice(&read_cycle.to_le_bytes());
        image.extend_from_slice(&ecall.to_le_bytes());
        cpu.load_binary(&image, 0).unwrap();
        cpu.exec(10).unwrap();
        assert_eq!(cpu.csr().mcause, 8, "ECALL from U-mode, jit={jit}");
    }
}

#[test]
fn riscv_cpu_is_auto_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<RiscvCpu>();
}

#[test]
fn misa_clear_c_is_ignored_when_next_fetch_would_be_misaligned() {
    let csrci_misa_4 = csr_enc(7, 0, 4, 0x301);
    let c_nop = 0x0001u16;
    for jit in [false, true] {
        let mut cpu = cpu_with_ram_type(
            &format!("misa-misaligned-{jit}"),
            0x1000,
            0x1000,
            RiscvCpuType::Virt,
        );
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.load_binary(&csrci_misa_4.to_le_bytes(), 2).unwrap();
        cpu.load_binary(&c_nop.to_le_bytes(), 6).unwrap();
        cpu.set_pc(0x1002);
        cpu.exec(1).unwrap();
        assert_ne!(cpu.csr().misa & (1 << 2), 0, "jit={jit}");
        assert!(cpu.csr().has_compressed(), "jit={jit}");
        assert_eq!(cpu.pc(), 0x1006, "jit={jit}");
        // The following compressed instruction still fetches and executes.
        cpu.exec(1).unwrap();
        assert_eq!(cpu.pc(), 0x1008, "jit={jit}");
    }
}

#[test]
fn misaligned_control_transfer_traps_without_c() {
    let csrci_misa_4 = csr_enc(7, 0, 4, 0x301);
    let jal_plus_2 = j_type(0x6F, 1, 2); // 0x1004 + 2 = 0x1006
    let jalr_to_2 = i_type(0x67, 1, 0, 0, 3); // (0 + 3) & !1 = 2
    let branch_plus_2 = b_type(0x63, 0, 0, 0, 2); // taken, target 0x1006
    for (name, insn, tval) in [
        ("jal", jal_plus_2, 0x1006u64),
        ("jalr", jalr_to_2, 2u64),
        ("branch", branch_plus_2, 0x1006u64),
    ] {
        for jit in [false, true] {
            let cpu = run_program_at(
                &format!("misaligned-{name}-{jit}"),
                RiscvCpuType::Virt,
                0x1000,
                0x1000,
                &[csrci_misa_4, insn],
                jit,
            );
            assert!(cpu.is_halted(), "{name} jit={jit}");
            assert_eq!(cpu.csr().mcause, 0, "{name} jit={jit}");
            assert_eq!(cpu.csr().mtval, tval, "{name} jit={jit}");
            assert_eq!(cpu.csr().mepc, 0x1004, "{name} jit={jit}");
            assert_eq!(cpu.reg(1), 0, "{name} jit={jit}: rd must not be written");
        }
    }
}

#[test]
fn fp_csr_write_marks_fs_dirty_and_updates_sd() {
    let csrwi_fcsr = csr_enc(5, 0, 0, 0x003);
    for jit in [false, true] {
        let mut cpu = cpu_with_ram_type(
            &format!("fp-csr-dirty-{jit}"),
            0x1000,
            0x1000,
            RiscvCpuType::Virt,
        );
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_INITIAL;
        cpu.load_binary(&csrwi_fcsr.to_le_bytes(), 0).unwrap();
        cpu.set_pc(0x1000);
        cpu.exec(1).unwrap();
        assert_eq!(
            cpu.csr().mstatus & csr::MSTATUS_FS_MASK,
            csr::MSTATUS_FS_DIRTY,
            "jit={jit}"
        );
        assert_ne!(
            cpu.csr().read(csr::MSTATUS, 0).unwrap() & (1 << 63),
            0,
            "jit={jit}"
        );
    }
}

#[test]
fn seip_software_injection_survives_platform_line_sync() {
    use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SwitchLine(AtomicBool);
    impl IrqLineSource for SwitchLine {
        fn is_asserted(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
    }

    let mut cpu = cpu_with_ram("seip-owner", 0x1000, 0x8000_0000);
    cpu.set_jit_enabled(false);
    let line = Arc::new(SwitchLine(AtomicBool::new(false)));
    cpu.set_irq_line(RiscvIrqLine::SExt, line.clone());
    let nops = [0x0000_0013u32; 4];
    for (i, insn) in nops.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .unwrap();
    }
    cpu.set_pc(0x8000_0000);

    // Software-injected MIP_SEIP survives a deasserted PLIC supervisor line.
    cpu.csr_mut().write(csr::MIP, csr::MIP_SEIP);
    cpu.exec(1).unwrap();
    assert_ne!(cpu.csr().mip & csr::MIP_SEIP, 0);

    // An asserted line owns and clears the bit when it later deasserts.
    line.0.store(true, Ordering::Relaxed);
    cpu.exec(1).unwrap();
    assert_ne!(cpu.csr().mip & csr::MIP_SEIP, 0);
    line.0.store(false, Ordering::Relaxed);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mip & csr::MIP_SEIP, 0);

    // Re-enabling the line sets it again.
    line.0.store(true, Ordering::Relaxed);
    cpu.exec(1).unwrap();
    assert_ne!(cpu.csr().mip & csr::MIP_SEIP, 0);
}

fn j_sw(imm: i32, rs2: u32, rs1: u32) -> u32 {
    let imm = imm as u32;
    ((imm >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (2 << 12) | ((imm & 0x1F) << 7) | 0x23
}

fn j_amo(f5: u32, rd: u32, f3: u32, rs1: u32, rs2: u32) -> u32 {
    (f5 << 27) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | 0x2F
}

fn j_ram_program(id: &str, memory: &[u32], jit: bool) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type(id, 8192, 0, RiscvCpuType::Virt);
    cpu.set_jit_enabled(jit);
    cpu.set_jit_hot_threshold(1);
    for (i, insn) in memory.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .unwrap();
    }
    cpu.set_pc(0);
    cpu.exec(100).unwrap();
    cpu
}

fn j_amo_flags(f5: u32, aq: bool, rl: bool, rd: u32, f3: u32, rs1: u32, rs2: u32) -> u32 {
    (f5 << 27)
        | ((aq as u32) << 26)
        | ((rl as u32) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (f3 << 12)
        | (rd << 7)
        | 0x2F
}

#[test]
fn jit_interpreter_parity_amo_ordering_flags() {
    let ecall = 0x0000_0073;
    let program = [
        i_type(0x13, 2, 0, 0, 0x400),
        i_type(0x13, 1, 0, 0, 7),
        j_sw(0, 1, 2),
        j_amo_flags(0x00, true, true, 3, 2, 2, 1), // amoadd.w.aqrl
        i_type(0x13, 1, 0, 0, 3),
        j_amo_flags(0x08, true, false, 4, 2, 2, 1), // amoor.w.aq
        j_amo_flags(0x01, false, true, 5, 2, 2, 1), // amoswap.w.rl
        j_amo_flags(0x04, false, false, 6, 2, 2, 1), // amoxor.w
        ecall,
    ];
    let interp = j_ram_program("amo-flags-interp", &program, false);
    let jit = j_ram_program("amo-flags-jit", &program, true);
    for cpu in [&interp, &jit] {
        assert!(cpu.is_halted());
        assert_eq!(cpu.reg(3), 7, "amoadd old value");
        assert_eq!(cpu.reg(4), 14, "amoor old value");
        assert_eq!(cpu.reg(5), 15, "amoswap old value");
        assert_eq!(cpu.reg(6), 3, "amoxor old value");
        assert_eq!(cpu.phys_read(0x400, 4), 0);
    }
    for reg in 0..32 {
        assert_eq!(jit.reg(reg), interp.reg(reg), "x{reg}");
    }
    assert_eq!(jit.csr().misa, interp.csr().misa);
}

#[test]
fn jit_interpreter_parity_lr_sc_and_alignment() {
    let ecall = 0x0000_0073;
    let program = [
        i_type(0x13, 2, 0, 0, 0x400),
        i_type(0x13, 1, 0, 0, 42),
        j_sw(0, 1, 2),
        j_amo(0x02, 3, 2, 2, 0), // lr.w x3, (x2)
        i_type(0x13, 4, 0, 0, 7),
        j_sw(0, 4, 2),           // overlapping store invalidates
        j_amo(0x03, 5, 2, 2, 4), // sc.w -> fail
        j_amo(0x02, 3, 2, 2, 0),
        j_amo(0x03, 6, 3, 2, 1), // sc.d -> size mismatch fail
        j_amo(0x02, 3, 2, 2, 0),
        i_type(0x13, 7, 0, 0, 99),
        j_amo(0x03, 8, 2, 2, 7), // sc.w -> succeed
        ecall,
    ];
    let interp = j_ram_program("amo-interp", &program, false);
    let jit = j_ram_program("amo-jit", &program, true);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(5), 1);
        assert_eq!(cpu.reg(6), 1);
        assert_eq!(cpu.reg(8), 0);
        assert_eq!(cpu.phys_read(0x400, 4), 99);
    }
    for reg in 0..32 {
        assert_eq!(jit.reg(reg), interp.reg(reg), "x{reg}");
    }
    assert_eq!(jit.csr().misa, interp.csr().misa);

    let misaligned = [
        i_type(0x13, 2, 0, 0, 0x402),
        i_type(0x13, 1, 0, 0, 1),
        j_amo(0x00, 3, 2, 2, 1), // amoadd.w at misaligned 0x402
    ];
    for jit_enabled in [false, true] {
        let cpu = run_program_at(
            &format!("amo-misaligned-{jit_enabled}"),
            RiscvCpuType::Virt,
            0x1000,
            0x1000,
            &misaligned,
            jit_enabled,
        );
        assert!(cpu.is_halted());
        assert_eq!(cpu.csr().mcause, 6);
        assert_eq!(cpu.csr().mtval, 0x402);
        assert_eq!(cpu.csr().mepc, 0x1008);
        assert_eq!(cpu.reg(3), 0);
    }
}

#[test]
fn valid_fence_tso_and_sfence_vma_still_decode() {
    for raw in [
        0x8330_000F,                                    // FENCE.TSO
        (0x09u32 << 25) | (2 << 20) | (1 << 15) | 0x73, // SFENCE.VMA
    ] {
        for jit in [false, true] {
            let cpu = run_program_at(
                &format!("valid-system-{jit}"),
                RiscvCpuType::Virt,
                0x1000,
                0x1000,
                &[raw, 0x0000_0073],
                jit,
            );
            assert!(cpu.is_halted(), "{raw:#010x} jit={jit}");
            assert_eq!(cpu.csr().mcause, 11, "{raw:#010x} jit={jit}");
        }
    }
}

#[test]
fn bitmanip_gating_matches_profile_and_misa_b() {
    let sh1add = bm_op(0x33, 0x10, 2, 3, 1, 2);
    let clz = bm_imm(0x13, 1, 3, 1, 0x600);
    let bset = bm_op(0x33, 0x14, 1, 3, 1, 2);
    let clmul = bm_op(0x33, 0x05, 1, 3, 1, 2);
    let setup = [i_type(0x13, 1, 0, 0, 3), i_type(0x13, 2, 0, 0, 5)];

    // IMA fixture implements none of the bitmanip extensions.
    for raw in [sh1add, clz, bset, clmul] {
        for jit in [false, true] {
            let program = [setup[0], setup[1], raw];
            let cpu = run_program_at(
                &format!("ima-bm-{jit}"),
                RiscvCpuType::RhetSimRv64Ima,
                0x1000,
                0x1000,
                &program,
                jit,
            );
            assert_eq!(cpu.csr().mcause, 2, "{raw:#010x} jit={jit}");
            assert_eq!(cpu.csr().mtval, u64::from(raw), "{raw:#010x} jit={jit}");
            assert_eq!(cpu.reg(3), 0, "{raw:#010x} jit={jit}");
        }
    }

    // U74 implements Zba+Zbb (without Zbs, so misa.B is absent).
    for (raw, expected) in [(sh1add, 11u64), (clz, 62u64)] {
        for jit in [false, true] {
            let program = [setup[0], setup[1], raw, 0x0000_0073];
            let cpu = run_program_at(
                &format!("u74-bm-{jit}"),
                RiscvCpuType::U74,
                0x1000,
                0x1000,
                &program,
                jit,
            );
            assert_eq!(cpu.csr().mcause, 11, "{raw:#010x} jit={jit}");
            assert_eq!(cpu.reg(3), expected, "{raw:#010x} jit={jit}");
        }
    }
    for raw in [bset, clmul] {
        for jit in [false, true] {
            let program = [setup[0], setup[1], raw];
            let cpu = run_program_at(
                &format!("u74-bm-trap-{jit}"),
                RiscvCpuType::U74,
                0x1000,
                0x1000,
                &program,
                jit,
            );
            assert_eq!(cpu.csr().mcause, 2, "{raw:#010x} jit={jit}");
            assert_eq!(cpu.csr().mtval, u64::from(raw));
        }
    }

    // Virt exposes misa.B; clearing it disables Zba/Zbb/Zbs but not separate Zbc.
    let csrrc_misa = csr_enc(3, 0, 2, 0x301);
    for jit in [false, true] {
        let program = [
            i_type(0x13, 1, 0, 0, 3),
            i_type(0x13, 2, 0, 0, 2),
            csrrc_misa,
            sh1add,
        ];
        let cpu = run_program_at(
            &format!("virt-b-clear-{jit}"),
            RiscvCpuType::Virt,
            0x1000,
            0x1000,
            &program,
            jit,
        );
        assert_eq!(cpu.csr().misa & (1 << 1), 0, "jit={jit}");
        assert_eq!(cpu.csr().mcause, 2, "jit={jit}");
        assert_eq!(cpu.csr().mtval, u64::from(sh1add), "jit={jit}");

        let program = [
            i_type(0x13, 1, 0, 0, 3),
            i_type(0x13, 2, 0, 0, 2),
            i_type(0x13, 3, 0, 0, 2), // B mask
            csr_enc(3, 0, 3, 0x301),
            clmul,
            0x0000_0073,
        ];
        let cpu = run_program_at(
            &format!("virt-zbc-after-b-clear-{jit}"),
            RiscvCpuType::Virt,
            0x1000,
            0x1000,
            &program,
            jit,
        );
        assert_eq!(cpu.csr().misa & (1 << 1), 0, "jit={jit}");
        assert_eq!(cpu.csr().mcause, 11, "jit={jit}");
        assert_eq!(cpu.reg(3), 6, "clmul is Zbc, independent of misa.B");
    }
}

fn run_jit_cache_limit_program(max_tb_entries: usize, max_jit_functions: usize) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type("jit-rebuild", 0x1000, 0x1000, RiscvCpuType::Virt);
    cpu.set_jit_enabled(true);
    cpu.set_jit_hot_threshold(1);
    cpu.jit
        .as_mut()
        .expect("JIT engine")
        .set_cache_limits(max_tb_entries, max_jit_functions);
    let insns = [
        addi(1, 0, 1),      // 0x1000
        j_type(0x6F, 0, 8), // 0x1004: jal x0, +8 -> 0x100c
        addi(2, 0, 99),     // 0x1008: skipped
        addi(2, 0, 2),      // 0x100c
        addi(3, 1, 2),      // 0x1010
        0x0000_0073u32,     // 0x1014: ecall
    ];
    for (index, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (index * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0x1000);
    cpu.exec(100).expect("run rebuild program");
    cpu
}

#[test]
fn jit_tb_cap_rebuilds_module_and_preserves_execution() {
    let cpu = run_jit_cache_limit_program(1, 100);
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 11);
    assert_eq!(cpu.reg(1), 1);
    assert_eq!(cpu.reg(2), 2);
    assert_eq!(cpu.reg(3), 3);
    let jit = cpu.jit.as_ref().expect("JIT engine");
    assert_eq!(jit.fallback_count(), 0);
    assert!(jit.module_rebuilds() >= 1, "TB cap must rebuild the module");
}

#[test]
fn jit_function_cap_rebuilds_module_and_preserves_execution() {
    let cpu = run_jit_cache_limit_program(100, 1);
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 11);
    assert_eq!(cpu.reg(1), 1);
    assert_eq!(cpu.reg(2), 2);
    assert_eq!(cpu.reg(3), 3);
    let jit = cpu.jit.as_ref().expect("JIT engine");
    assert_eq!(jit.fallback_count(), 0);
    assert!(
        jit.module_rebuilds() >= 1,
        "JIT function cap must rebuild the module"
    );
}

#[test]
fn fast_tlb_respects_subpage_pmp_permissions() {
    for jit in [false, true] {
        let mut cpu = cpu_with_ram("fast-tlb-pmp", 0x1_0000, 0);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        // S-mode PMP: entry 0 allows a 64-byte code region at 0; entry 1
        // allows only the 4 bytes at 0x1000..0x1004 inside data page 0x1000.
        // Everything else in S-mode defaults to deny.
        cpu.csr_mut().pmpaddr[0] = 64 / 8 - 1; // NAPOT 64 bytes at 0
        cpu.csr_mut().pmpcfg[0] = 0x1D; // NAPOT | R | X
        cpu.csr_mut().pmpaddr[1] = 0x1000 >> 2;
        cpu.csr_mut().pmpcfg[0] |= 0x11 << 8; // NA4 | R
        cpu.load_binary(&0x1122_3344u32.to_le_bytes(), 0x1000)
            .expect("load data");
        let program = [
            (1 << 12) | (1 << 7) | 0x37, // lui x1, 1 -> 0x1000
            i_type(0x03, 2, 2, 1, 0),    // lw x2, 0(x1) allowed
            i_type(0x03, 3, 2, 1, 4),    // lw x3, 4(x1) denied
            0x0000_0073,                 // ecall
        ];
        for (index, insn) in program.iter().enumerate() {
            cpu.load_binary(&insn.to_le_bytes(), (index * 4) as u64)
                .expect("load program");
        }
        cpu.set_priv_mode(csr::PRV_S);
        cpu.set_pc(0);
        cpu.exec(100).expect("execute");

        assert!(cpu.is_halted(), "jit={jit} pc={:#x}", cpu.pc());
        assert_eq!(cpu.csr().mcause, 5, "load access fault jit={jit}");
        assert_eq!(cpu.csr().mtval, 0x1004, "jit={jit}");
        assert_eq!(cpu.reg(2), 0x1122_3344, "first load allowed jit={jit}");
        assert_eq!(cpu.reg(3), 0, "sub-page denied load must not run jit={jit}");
        if jit {
            let stats = cpu.jit_stats().expect("jit stats");
            assert!(stats.0 > 0, "JIT must compile the block: {stats:?}");
        }
    }
}

#[test]
fn fmadd_s_with_rs3_f8_does_not_require_double_precision() {
    let insns = [
        fp_fma(0x43, 0x00, 9, 1, 2, 8), // fmadd.s f9, f1, f2, f8 (funct7 == 0x20)
        0x0000_0073,                    // ecall
    ];
    let setup = |cpu: &mut RiscvCpu| {
        cpu.csr_mut().misa &= !(1 << 3); // disable D while keeping F
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_DIRTY;
        cpu.set_fp32(1, 2.0);
        cpu.set_fp32(2, 3.0);
        cpu.set_fp32(8, 4.0);
    };
    let jit_cpu = run_jit_parity_program_setup(&insns, true, setup);
    let interp_cpu = run_jit_parity_program_setup(&insns, false, setup);
    assert_jit_lowered(&jit_cpu);
    assert_jit_parity(&jit_cpu, &interp_cpu);
    assert_eq!(jit_cpu.fp32(9), 10.0);
    assert_eq!(interp_cpu.fp32(9), 10.0);
}
