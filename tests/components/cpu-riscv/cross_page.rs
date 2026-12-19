//! Cross-page load/store translations for interpreter, JIT and FP paths.

#[path = "../../support/cpu.rs"]
mod cpu_support;

use cpu_support::cpu_with_ram_type;
use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::boot::MachineCoreControl;
use rhetsim_cpu_riscv::csr::{MSTATUS_FS_DIRTY, MSTATUS_MPRV};
use rhetsim_cpu_riscv::{RiscvCpu, RiscvCpuType};

const PTE_V: u64 = 1 << 0;
const PTE_R: u64 = 1 << 1;
const PTE_W: u64 = 1 << 2;
const PTE_A: u64 = 1 << 6;
const PTE_D: u64 = 1 << 7;

fn pte(ppn: u64, flags: u64) -> u64 {
    (ppn << 10) | flags
}

fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

fn lui(rd: u32, imm: u32) -> u32 {
    (imm << 12) | (rd << 7) | 0x37
}

fn load_x(rd: u32, rs1: u32) -> u32 {
    (rs1 << 15) | (3 << 12) | (rd << 7) | 0x03
}

fn store_x(rs2: u32, rs1: u32) -> u32 {
    (rs2 << 20) | (rs1 << 15) | (3 << 12) | 0x23
}

fn fp_load(rd: u32, rs1: u32) -> u32 {
    (rs1 << 15) | (3 << 12) | (rd << 7) | 0x07
}

fn fp_store(rs2: u32, rs1: u32) -> u32 {
    (rs2 << 20) | (rs1 << 15) | (3 << 12) | 0x27
}

fn setup_cpu(second_flags: u64, pmp_whole_space: bool, jit: bool) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type("cross-page", 0x1_0000, 0, RiscvCpuType::default());
    if jit {
        cpu.set_jit_enabled(true);
        cpu.set_jit_hot_threshold(1);
    } else {
        cpu.set_jit_enabled(false);
    }
    if pmp_whole_space {
        cpu.csr_mut().pmpaddr[0] = (1 << 54) - 1;
        cpu.csr_mut().pmpcfg[0] = 0x1F;
    } else {
        // Allow S/U access only to the first data page at 0x4000..0x4fff.
        cpu.csr_mut().pmpaddr[0] = (0x4000 >> 2) | (4096 / 8 - 1);
        cpu.csr_mut().pmpcfg[0] = 0x1B;
    }
    let mut write = |offset: u64, value: u64| {
        cpu.load_binary(&value.to_le_bytes(), offset)
            .expect("load binary")
    };
    write(0x1000, pte(2, PTE_V));
    write(0x2000, pte(3, PTE_V));
    let rw = PTE_V | PTE_R | PTE_W | PTE_A | PTE_D;
    write(0x3008, pte(4, rw));
    write(0x3000 + 2 * 8, pte(6, PTE_V | second_flags | PTE_A | PTE_D));
    write(0x3000 + 3 * 8, pte(8, rw));
    write(0x3000 + 4 * 8, pte(9, rw));
    cpu.csr_mut().satp = (8u64 << 60) | 1;
    cpu.csr_mut().mstatus = MSTATUS_MPRV | (1 << 11) | MSTATUS_FS_DIRTY;
    cpu
}

fn write_code(cpu: &mut RiscvCpu, insns: &[u32]) {
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
}

#[test]
fn interpreter_cross_page_load_and_store_use_both_translations() {
    let mut cpu = setup_cpu(PTE_V | PTE_R | PTE_W, true, false);
    cpu.load_binary(&[0x01, 0x02, 0x03, 0x04], 0x4FFC)
        .expect("load data");
    cpu.load_binary(&[0x05, 0x06, 0x07, 0x08], 0x6000)
        .expect("load data");
    write_code(&mut cpu, &[load_x(6, 5), store_x(7, 5)]);
    cpu.set_reg(5, 0x1FFC);
    cpu.set_reg(7, 0xAABB_CCDD_EEFF_0011);
    cpu.set_pc(0);
    cpu.exec(10).expect("run");
    assert_eq!(cpu.reg(6), 0x0807_0605_0403_0201);
    assert_eq!(cpu.phys_read(0x4FFC, 4), 0xEEFF_0011);
    assert_eq!(cpu.phys_read(0x6000, 4), 0xAABB_CCDD);
    assert_eq!(cpu.phys_read(0x5000, 4), 0);
}

#[test]
fn interpreter_cross_page_store_faults_before_writing_first_page() {
    let mut cpu = setup_cpu(PTE_V | PTE_R, true, false);
    cpu.load_binary(&[0xAA; 4], 0x4FFC).expect("prefill");
    cpu.load_binary(&[0xBB; 4], 0x6000).expect("prefill");
    write_code(&mut cpu, &[store_x(7, 5)]);
    cpu.set_reg(5, 0x1FFC);
    cpu.set_reg(7, 0x1122_3344_5566_7788);
    cpu.set_pc(0);
    cpu.exec(1).expect("faulting run");
    assert_eq!(cpu.csr().mcause, 15);
    assert_eq!(cpu.csr().mtval, 0x2000);
    assert_eq!(cpu.phys_read(0x4FFC, 4), 0xAAAA_AAAA);
    assert_eq!(cpu.phys_read(0x6000, 4), 0xBBBB_BBBB);
}

#[test]
fn cross_page_store_faults_when_second_page_is_pmp_denied() {
    let mut cpu = setup_cpu(PTE_V | PTE_R | PTE_W, false, false);
    cpu.load_binary(&[0xCC; 4], 0x4FFC).expect("prefill");
    cpu.load_binary(&[0xDD; 4], 0x6000).expect("prefill");
    write_code(&mut cpu, &[store_x(7, 5)]);
    cpu.set_reg(5, 0x1FFC);
    cpu.set_reg(7, 0x1122_3344_5566_7788);
    cpu.set_pc(0);
    cpu.exec(1).expect("pmp-faulting run");
    assert_eq!(cpu.csr().mcause, 7);
    assert_eq!(cpu.csr().mtval, 0x2000);
    assert_eq!(cpu.phys_read(0x4FFC, 4), 0xCCCC_CCCC);
    assert_eq!(cpu.phys_read(0x6000, 4), 0xDDDD_DDDD);
}

fn run_cross_page_program(jit: bool) -> (u64, u64, u64, u64) {
    let mut cpu = setup_cpu(PTE_V | PTE_R | PTE_W, true, jit);
    cpu.load_binary(&[0x01, 0x02, 0x03, 0x04], 0x4FFC)
        .expect("load data");
    cpu.load_binary(&[0x05, 0x06, 0x07, 0x08], 0x6000)
        .expect("load data");
    write_code(
        &mut cpu,
        &[
            lui(5, 2),
            addi(5, 5, -4), // x5 = VA 0x1ffc
            load_x(6, 5),
            lui(7, 0x12345),
            addi(7, 7, 0x678), // x7 = 0x12345678
            store_x(7, 5),
            0x0000_0073, // ecall -> halt
        ],
    );
    cpu.set_pc(0);
    cpu.exec(100).expect("run");
    assert!(cpu.is_halted(), "program should halt");
    assert_eq!(cpu.reg(6), 0x0807_0605_0403_0201);
    assert_eq!(cpu.reg(7), 0x1234_5678);
    if jit {
        let (compiles, executions, _, _) = cpu.jit_stats().expect("JIT engine");
        assert!(compiles > 0 && executions > 0, "JIT should have run");
    }
    (
        cpu.reg(6),
        cpu.reg(7),
        cpu.phys_read(0x4FFC, 4),
        cpu.phys_read(0x6000, 4),
    )
}

#[test]
fn jit_cross_page_load_and_store_match_interpreter() {
    let interpreter = run_cross_page_program(false);
    let jit = run_cross_page_program(true);
    assert_eq!(jit, interpreter);
    assert_eq!(jit.2, 0x1234_5678);
    assert_eq!(jit.3, 0);
}

#[test]
fn fp_cross_page_load_and_store_match_interpreter() {
    fn run(jit: bool) -> (u64, u64, u64) {
        let mut cpu = setup_cpu(PTE_V | PTE_R | PTE_W, true, jit);
        cpu.load_binary(&[0x01, 0x02, 0x03, 0x04], 0x4FFC)
            .expect("load data");
        cpu.load_binary(&[0x05, 0x06, 0x07, 0x08], 0x6000)
            .expect("load data");
        write_code(
            &mut cpu,
            &[
                lui(5, 2),
                addi(5, 5, -4), // x5 = VA 0x1ffc (source)
                lui(6, 4),
                addi(6, 6, -4), // x6 = VA 0x3ffc (destination)
                fp_load(1, 5),
                fp_store(1, 6),
                0x0000_0073,
            ],
        );
        cpu.set_pc(0);
        cpu.exec(100).expect("run");
        assert!(cpu.is_halted(), "FP program should halt");
        (
            cpu.freg(1),
            cpu.phys_read(0x8FFC, 4),
            cpu.phys_read(0x9000, 4),
        )
    }
    let interpreter = run(false);
    let jit = run(true);
    assert_eq!(interpreter.0, 0x0807_0605_0403_0201);
    assert_eq!(interpreter, jit);
    assert_eq!(jit.1, 0x0403_0201);
    assert_eq!(jit.2, 0x0807_0605);
}
