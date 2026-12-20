// Instruction encodings are written with explicit zero fields for clarity.
#![allow(clippy::identity_op)]
#[path = "../../../support/cpu.rs"]
mod cpu_support;

use cpu_support::{cpu_with_ram, cpu_with_ram_type};
use rhetsim_cpu_riscv::csr;

use rhetsim_cpu_riscv::cpu::*;
use rhetsim_cpu_riscv::fp_math;
use rhetsim_cpu_riscv::pmp;
use rhetsim_cpu_riscv::profile::RiscvCpuType;
use rhetsim_kit::backend::ExecutionBackend;
use rhetsim_kit::boot::MachineCoreControl;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::mem::MemAccessSize;
use std::sync::Arc;

fn cpu_with(insns: &[u32]) -> RiscvCpu {
    cpu_with_type(insns, RiscvCpuType::default())
}

fn cpu_with_type(insns: &[u32], cpu_type: RiscvCpuType) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type("test", 4096, 0x8000_0000, cpu_type);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu
}

/// Vector tests run on the C908-with-V profile; the execution gate
/// rejects vector instructions on profiles without V.
fn vector_cpu(insns: &[u32]) -> RiscvCpu {
    cpu_with_type(insns, RiscvCpuType::THeadC908V)
}

fn vector_alu_word(funct6: u32, funct3: u32, vm: u32, vs2: u32, vs1: u32) -> u32 {
    vector_alu_word_rd(funct6, funct3, vm, 11, vs2, vs1)
}

fn vector_alu_word_rd(funct6: u32, funct3: u32, vm: u32, vd: u32, vs2: u32, vs1: u32) -> u32 {
    (funct6 << 26) | (vm << 25) | (vs2 << 20) | (vs1 << 15) | (funct3 << 12) | (vd << 7) | 0x57
}

fn vector_mem_word(
    opcode: u32,
    funct3: u32,
    mop: u32,
    vm: u32,
    field: u32,
    nf: u32,
    rs1: u32,
) -> u32 {
    vector_mem_word_vd(opcode, funct3, mop, vm, field, nf, rs1, 8)
}

#[allow(clippy::too_many_arguments)]
fn vector_mem_word_vd(
    opcode: u32,
    funct3: u32,
    mop: u32,
    vm: u32,
    field: u32,
    nf: u32,
    rs1: u32,
    vd: u32,
) -> u32 {
    (nf << 29)
        | (mop << 26)
        | (vm << 25)
        | (field << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | (vd << 7)
        | opcode
}

/// Run `insns` on a V-capable CPU and require the last one to trap with
/// the instruction word in `mtval`.
fn expect_vector_trap(insns: &[u32]) {
    let mut cpu = vector_cpu(insns);
    enable_vector(&mut cpu);
    cpu.exec(insns.len() as u64).unwrap();
    let raw = *insns.last().expect("at least one instruction");
    assert_eq!(cpu.csr().mcause, 2, "{raw:08x}");
    assert_eq!(cpu.csr().mtval, u64::from(raw), "{raw:08x}");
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

#[test]
fn test_addi() {
    let mut cpu = cpu_with(&[
        0x02A00093, // ADDI x1, x0, 42
        0x00000073, // ECALL
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 42);
    assert!(cpu.is_halted());
}

#[test]
fn test_add_sub() {
    let mut cpu = cpu_with(&[
        0x00A00093, // ADDI x1, x0, 10
        0x01400113, // ADDI x2, x0, 20
        0x002081B3, // ADD x3, x1, x2
        0x40208233, // SUB x4, x1, x2
        0x00000073, // ECALL
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(3), 30);
    assert_eq!(cpu.reg(4) as i64, -10);
}

#[test]
fn test_lui() {
    let mut cpu = cpu_with(&[
        0x123450B7, // LUI x1, 0x12345
        0x00000073, // ECALL
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 0x12345000);
}

#[test]
fn test_store_load() {
    let mut cpu = cpu_with_ram("test", 8192, 0);
    let insns: Vec<u32> = vec![
        0x02A00093, // ADDI x1, x0, 42
        0x10000113, // ADDI x2, x0, 256
        0x00112023, // SW x1, 0(x2)
        0x00012183, // LW x3, 0(x2)
        0x00000073, // ECALL
    ];
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 42);
    assert_eq!(cpu.reg(3), 42);
}

#[test]
fn test_branch_taken() {
    let mut cpu = cpu_with(&[0x00A00093, 0x00A00113, 0x00208463, 0x06400093, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 10);
}

#[test]
fn test_branch_not_taken() {
    let mut cpu = cpu_with(&[0x00A00093, 0x01400113, 0x00208463, 0x06400093, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 100);
}

#[test]
fn test_jal() {
    let mut cpu = cpu_with(&[0x008000EF, 0x06400093, 0x00000073]);
    let base = cpu.pc();
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), base + 4);
}

#[test]
fn test_uart_output() {
    use rhetsim_core::mem::{MemAttrs, MemTarget};
    use rhetsim_io_uart::Uart;

    let uart_addr = 0x1000_0000u64;
    let uart = Arc::new(Uart::new("uart0"));
    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base(
        "dram0",
        4096,
        0x8000_0000,
    ));
    let mut bus = MemBus::new("sys-bus");
    bus.map(
        dram as Arc<dyn MemTarget>,
        0x8000_0000,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        uart.clone() as Arc<dyn MemTarget>,
        uart_addr,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let mut cpu = RiscvCpu::with_bus("test", Arc::new(bus), 0x8000_0000);
    let insns: Vec<u32> = vec![0x10000137, 0x04800093, 0x00110023, 0x00000073];
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.exec(10).unwrap();
    assert_eq!(uart.take_output(), b"H");
}

#[test]
fn test_save_load_state() {
    let mut cpu = cpu_with(&[0x02A00093, 0x00000073]);
    cpu.exec(10).unwrap();
    let state = cpu.save_state().unwrap();
    let mut cpu2 = cpu_with_ram("test2", 4096, 0x8000_0000);
    cpu2.load_state(&state).unwrap();
    assert_eq!(cpu2.reg(1), 42);
    assert!(cpu2.is_halted());
}

#[test]
fn test_loop_countdown() {
    let mut cpu = cpu_with(&[0x00500093, 0xFFF08093, 0xFE009EE3, 0x00000073]);
    cpu.exec(100).unwrap();
    assert_eq!(cpu.reg(1), 0);
    assert!(cpu.is_halted());
}

#[test]
fn test_x0_always_zero() {
    let mut cpu = cpu_with(&[0x02A00013, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(0), 0);
}

#[test]
fn test_bus_backed_read_write() {
    use rhetsim_kit::mem::MemAttrs;
    use rhetsim_kit::security::SecurityWorld;

    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base("dram0", 64 * 1024, 0));
    let mut bus = MemBus::new("sys-bus");
    bus.map(
        dram.clone() as Arc<dyn rhetsim_kit::mem::MemTarget>,
        0,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    let mut cpu = RiscvCpu::with_bus("rv-core0", bus.clone(), 0);
    let insns: Vec<u32> = vec![0x06300093, 0x10000113, 0x00112023, 0x00012183, 0x00000073];
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 99);
    assert_eq!(cpu.reg(3), 99);
    assert!(cpu.is_halted());
    let val = bus
        .read(0x100, MemAccessSize::U32, 0, SecurityWorld::Root)
        .unwrap();
    assert_eq!(val, 99);
}

#[test]
fn test_csrrw() {
    let csrrw = (0x340 << 20) | (2 << 15) | (1 << 12) | (1 << 7) | 0x73;
    let mut cpu = cpu_with(&[0x06400113, csrrw, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 0);
    assert_eq!(cpu.csr().mscratch, 100);
}

#[test]
fn test_csrrs_mie() {
    let csrrs = (0x304 << 20) | (1 << 15) | (2 << 12) | (2 << 7) | 0x73;
    let mut cpu = cpu_with(&[0x08000093, csrrs, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.csr().mie, 128);
}

#[test]
fn test_mul() {
    let mul = (0x01 << 25) | (2 << 20) | (1 << 15) | (0 << 12) | (3 << 7) | 0x33;
    let mut cpu = cpu_with(&[0x00700093, 0x00600113, mul, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(3), 42);
}

#[test]
fn test_div() {
    let div = (0x01 << 25) | (2 << 20) | (1 << 15) | (4 << 12) | (3 << 7) | 0x33;
    let mut cpu = cpu_with(&[0x02A00093, 0x00700113, div, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(3), 6);
}

#[test]
fn test_div_by_zero() {
    let div = (0x01 << 25) | (2 << 20) | (1 << 15) | (4 << 12) | (3 << 7) | 0x33;
    let mut cpu = cpu_with(&[0x02A00093, 0x00000113, div, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(3), u64::MAX);
}

#[test]
fn test_rem() {
    let rem = (0x01 << 25) | (2 << 20) | (1 << 15) | (6 << 12) | (3 << 7) | 0x33;
    let mut cpu = cpu_with(&[0x02B00093, 0x00700113, rem, 0x00000073]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(3), 1);
}

#[test]
fn test_lr_sc_w() {
    let mut cpu = cpu_with_ram("test", 8192, 0);
    let sw = (0 << 25) | (1 << 20) | (2 << 15) | (2 << 12) | (0 << 7) | 0x23;
    let lr_w = (0x02 << 27) | (0 << 20) | (2 << 15) | (2 << 12) | (3 << 7) | 0x2F;
    let sc_w = (0x03 << 27) | (4 << 20) | (2 << 15) | (2 << 12) | (5 << 7) | 0x2F;
    let lw_x6 = (0 << 20) | (2 << 15) | (2 << 12) | (6 << 7) | 0x03;
    let insns: Vec<u32> = vec![
        0x02A00093, 0x10000113, sw, lr_w, 0x06300213, sc_w, lw_x6, 0x00000073,
    ];
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    cpu.exec(20).unwrap();
    assert_eq!(cpu.reg(3), 42);
    assert_eq!(cpu.reg(5), 0);
    assert_eq!(cpu.reg(6), 99);
}

#[test]
fn test_amoadd_w() {
    let mut cpu = cpu_with_ram("test", 8192, 0);
    let sw = (0 << 25) | (1 << 20) | (2 << 15) | (2 << 12) | (0 << 7) | 0x23;
    let amoadd_w = (0x00 << 27) | (4 << 20) | (2 << 15) | (2 << 12) | (3 << 7) | 0x2F;
    let lw_x5 = (0 << 20) | (2 << 15) | (2 << 12) | (5 << 7) | 0x03;
    let insns: Vec<u32> = vec![
        0x00A00093, 0x10000113, sw, 0x00500213, amoadd_w, lw_x5, 0x00000073,
    ];
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    cpu.exec(20).unwrap();
    assert_eq!(cpu.reg(3), 10);
    assert_eq!(cpu.reg(5), 15);
}

#[test]
fn test_trap_delivery_and_mret() {
    let mut cpu = cpu_with_ram("test", 8192, 0);
    let csrrw_mtvec = (0x305 << 20) | (1 << 15) | (1 << 12) | (0 << 7) | 0x73;
    let csrrs_mie = (0x304 << 20) | (2 << 15) | (2 << 12) | (0 << 7) | 0x73;
    let csrrs_mstatus = (0x300 << 20) | (3 << 15) | (2 << 12) | (0 << 7) | 0x73;
    let main_code: Vec<u32> = vec![
        0x10000093,
        csrrw_mtvec,
        0x08000113,
        csrrs_mie,
        0x00800193,
        csrrs_mstatus,
        0x02A00593,
        0x00000073,
    ];
    for (i, insn) in main_code.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    let mret = 0x30200073u32;
    let csrrc_mie = (0x304u32 << 20) | (9 << 15) | (3 << 12) | (0 << 7) | 0x73;
    let handler: Vec<u32> = vec![0x00100513, 0x08000493, csrrc_mie, mret];
    for (i, insn) in handler.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (0x100 + i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    cpu.exec(6).unwrap();
    assert!(!cpu.is_halted());
    cpu.csr_mut().mip |= csr::MIP_MTIP;
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(10), 1);
    assert_eq!(cpu.reg(11), 42);
}

// ── Privilege mode tests ──────────────────────────────────

#[test]
fn test_m_to_s_mode_transition() {
    // M-mode code: set mepc, set MPP=S, MRET → enter S-mode
    // S-mode code: set x10 = 1, ECALL → back to M-mode
    // M-mode handler: set x11 = 1, halt
    let mut cpu = cpu_with_ram("test", 0x10000, 0);
    // PMP default-denies S/U accesses without a matching entry, so
    // cover the whole address space like firmware would.
    cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
    cpu.csr_mut().pmpcfg[0] = 0x1F; // NAPOT | R | W | X

    // mepc = 0x200 (S-mode entry)
    let csrrw_mepc = (0x341u32 << 20) | (1 << 15) | (1 << 12) | (0 << 7) | 0x73;
    // mstatus: set MPP to S-mode (01 << 11) and MIE
    let csrrw_mstatus = (0x300u32 << 20) | (2 << 15) | (1 << 12) | (0 << 7) | 0x73;
    // mtvec = 0x100 (M-mode trap handler)
    let csrrw_mtvec = (0x305u32 << 20) | (3 << 15) | (1 << 12) | (0 << 7) | 0x73;
    let mret = 0x30200073u32;

    let m_code: Vec<u32> = vec![
        0x20000093, // ADDI x1, x0, 0x200 (S-mode entry)
        csrrw_mepc, // CSRRW x0, mepc, x1
        0x00800113, // ADDI x2, x0, 0x008 (MIE bit)
        // MPP = S-mode (1 << 11 = 0x800)
        0x00001137,    // LUI x2, 0x1
        0x80010113,    // ADDI x2, x2, -0x800 → x2 = 0x800
        csrrw_mstatus, // CSRRW x0, mstatus, x2
        0x10000193,    // ADDI x3, x0, 0x100 (handler)
        csrrw_mtvec,   // CSRRW x0, mtvec, x3
        mret,          // MRET → S-mode at 0x200
    ];
    for (i, insn) in m_code.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }

    // S-mode code at 0x200
    let s_code: Vec<u32> = vec![
        0x00100513, // ADDI x10, x0, 1
        0x00000073, // ECALL → trap to M-mode (cause 9)
    ];
    for (i, insn) in s_code.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (0x200 + i * 4) as u64)
            .expect("load binary");
    }

    // M-mode trap handler at 0x100. The handler spins after setting the
    // marker so the CPU stops on the exec budget with mcause intact.
    let handler: Vec<u32> = vec![
        0x00100593, // ADDI x11, x0, 1
        0x0000006F, // JAL x0, 0 (self-loop)
    ];
    for (i, insn) in handler.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (0x100 + i * 4) as u64)
            .expect("load binary");
    }

    cpu.set_pc(0);
    cpu.exec(50).unwrap();

    assert_eq!(cpu.reg(10), 1); // S-mode executed
    assert_eq!(cpu.reg(11), 1); // M-mode handler executed
    assert_eq!(cpu.csr().mcause, 9); // ecall from S-mode
}

// ── XThead vendor instructions ─────────────────────────────

fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

fn sd(rs2: u32, rs1: u32, imm: i32) -> u32 {
    let imm = imm as u32 & 0xFFF;
    ((imm >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (3 << 12) | ((imm & 0x1F) << 7) | 0x23
}

fn th_r(funct7: u32, rd: u32, rs1: u32, rs2: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (1 << 12) | (rd << 7) | 0x0B
}

fn th_ext_raw(funct3: u32, rd: u32, rs1: u32, msb: u32, lsb: u32) -> u32 {
    (msb << 26) | (lsb << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x0B
}

fn th_inc(funct3: u32, hi5: u32, rd: u32, rs1: u32, imm5: i32, imm2: u32) -> u32 {
    (hi5 << 27)
        | ((imm2 & 0x3) << 25)
        | ((imm5 as u32 & 0x1F) << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | (rd << 7)
        | 0x0B
}

fn th_idx(funct3: u32, hi5: u32, rd: u32, rs1: u32, rs2: u32, imm2: u32) -> u32 {
    (hi5 << 27)
        | ((imm2 & 0x3) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | (rd << 7)
        | 0x0B
}

fn th_pair(funct3: u32, hi5: u32, rd1: u32, rs: u32, rd2: u32, sh2: u32) -> u32 {
    (hi5 << 27)
        | ((sh2 & 0x3) << 25)
        | (rd2 << 20)
        | (rs << 15)
        | (funct3 << 12)
        | (rd1 << 7)
        | 0x0B
}

fn run_thead(insns: &[u32], setup: impl FnOnce(&mut RiscvCpu)) -> RiscvCpu {
    let mut cpu = cpu_with_ram("thead", 8192, 0);
    setup(&mut cpu);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0);
    cpu.exec(64).unwrap();
    cpu
}

#[test]
fn test_thead_addsl_and_condmov() {
    let cpu = run_thead(
        &[
            addi(1, 0, 5),
            addi(2, 0, 3),
            th_r(0x01, 3, 1, 2), // th.addsl1
            addi(4, 0, 0),
            th_r(0x20, 4, 1, 4), // th.mveqz (rs2 == 0)
            th_r(0x21, 4, 2, 1), // th.mvnez (rs2 != 0)
            0x00000073,
        ],
        |_| {},
    );
    assert_eq!(cpu.reg(3), 11);
    assert_eq!(cpu.reg(4), 3);
}

#[test]
fn test_thead_srriw() {
    let cpu = run_thead(
        &[
            0x800000B7,          // LUI x1, 0x80000
            addi(1, 1, 1),       // x1 = 0x8000_0001
            th_r(0x0A, 1, 1, 1), // th.srriw x1, x1, 1
            0x12345137,          // LUI x2, 0x12345
            addi(2, 2, 0x678),   // x2 = 0x1234_5678
            th_r(0x0A, 2, 2, 8), // th.srriw x2, x2, 8
            0x1503130B,          // the official rootfs th.srriw x6, x6, 16
            0x00000073,          // ecall
        ],
        |cpu| {
            cpu.regs[6] = 0x1234_5678;
        },
    );
    assert_eq!(cpu.reg(1), 0xFFFF_FFFF_C000_0000);
    assert_eq!(cpu.reg(2), 0x7812_3456);
    assert_eq!(cpu.reg(6), 0x5678_1234);
}

#[test]
fn test_thead_extract() {
    let cpu = run_thead(
        &[
            0x123450B7,                 // LUI x1, 0x12345
            addi(1, 1, 0x6F8),          // x1 = 0x1234_56F8
            th_ext_raw(2, 2, 1, 7, 0),  // th.ext  x2, x1, 7, 0
            th_ext_raw(3, 3, 1, 7, 0),  // th.extu x3, x1, 7, 0
            th_ext_raw(2, 4, 1, 15, 8), // th.ext  x4, x1, 15, 8
            0x00000073,
        ],
        |_| {},
    );
    assert_eq!(cpu.reg(2), u64::MAX - 7); // 0xF8 sign-extended
    assert_eq!(cpu.reg(3), 0xF8);
    assert_eq!(cpu.reg(4), 0x56);
}

#[test]
fn test_thead_mac() {
    let cpu = run_thead(
        &[
            addi(1, 0, 3),
            addi(2, 0, 4),
            addi(3, 0, 10),
            th_r(0x10, 3, 1, 2), // th.mula: 10 + 12
            th_r(0x11, 3, 1, 2), // th.muls: 22 - 12
            addi(4, 0, 1),
            th_r(0x12, 4, 1, 2), // th.mulaw: 1 + 12
            0x00000073,
        ],
        |_| {},
    );
    assert_eq!(cpu.reg(3), 10);
    assert_eq!(cpu.reg(4), 13);
}

#[test]
fn test_thead_fmv_and_rev() {
    let cpu = run_thead(
        &[
            th_r(0x60, 1, 3, 0), // th.fmv.x.hw x1, f3
            addi(2, 0, 0x7AB),
            th_r(0x50, 3, 2, 0), // th.fmv.hw.x f3, x2
            addi(4, 0, 0),
            th_r(0x41, 5, 1, 0), // th.rev x5, x1
            0x00000073,
        ],
        |cpu| cpu.fregs[3] = 0x1234_5678_9ABC_DEF0,
    );
    assert_eq!(cpu.reg(1), 0x1234_5678);
    assert_eq!(cpu.fregs[3], 0x0000_07AB_9ABC_DEF0);
    assert_eq!(cpu.reg(5), 0x78563412_00000000);
}

#[test]
fn test_thead_meminc() {
    let cpu = run_thead(
        &[
            sd(3, 1, 0),                 // SD x3, 0(x1)
            th_inc(4, 0x0F, 2, 1, 8, 0), // th.ldia x2, 8(x1)
            0x00000073,
        ],
        |cpu| {
            cpu.set_reg(1, 0x100);
            cpu.set_reg(3, 0x1122_3344_5566_7788);
        },
    );
    assert_eq!(cpu.reg(2), 0x1122_3344_5566_7788);
    assert_eq!(cpu.reg(1), 0x108);
}

#[test]
fn test_thead_memidx() {
    let cpu = run_thead(
        &[
            th_idx(5, 0x0C, 3, 1, 2, 1), // th.srd x3, (x2 << 1)(x1)
            th_idx(4, 0x0C, 4, 1, 2, 1), // th.lrd x4, (x2 << 1)(x1)
            0x00000073,
        ],
        |cpu| {
            cpu.set_reg(1, 0x100);
            cpu.set_reg(2, 4);
            cpu.set_reg(3, 0xDEAD_BEEF_CAFE_1234);
        },
    );
    assert_eq!(cpu.reg(4), 0xDEAD_BEEF_CAFE_1234);
}

#[test]
fn test_thead_mempair() {
    let cpu = run_thead(
        &[
            th_pair(5, 0x1F, 2, 1, 3, 1), // th.sdd x2, x3, 16(x1)
            th_pair(4, 0x1F, 2, 1, 3, 1), // th.ldd x2, x3, 16(x1)
            0x00000073,
        ],
        |cpu| {
            cpu.set_reg(1, 0x100);
            cpu.set_reg(2, 0x1111_2222_3333_4444);
            cpu.set_reg(3, 0x5555_6666_7777_8888);
        },
    );
    assert_eq!(cpu.reg(2), 0x1111_2222_3333_4444);
    assert_eq!(cpu.reg(3), 0x5555_6666_7777_8888);
}

#[test]
fn test_thead_fmemidx() {
    let cpu = run_thead(
        &[
            th_idx(7, 0x08, 3, 1, 2, 2), // th.fsrw f3, (x2 << 2)(x1)
            th_idx(6, 0x08, 4, 1, 2, 2), // th.flrw f4, (x2 << 2)(x1)
            0x00000073,
        ],
        |cpu| {
            cpu.set_reg(1, 0x100);
            cpu.set_reg(2, 4);
            cpu.fregs[3] = 0xFFFF_FFFF_1122_3344;
        },
    );
    assert_eq!(cpu.fregs[4], 0xFFFF_FFFF_1122_3344);
}

#[test]
fn test_thead_cmo_is_nop() {
    let cpu = run_thead(
        &[
            0x0010000B, // th.dcache.call
            addi(1, 0, 7),
            0x00000073,
        ],
        |_| {},
    );
    assert_eq!(cpu.reg(1), 7);
}

#[test]
fn test_pmp_denies_s_mode_load() {
    let mut cpu = cpu_with_ram("pmp", 0x10000, 0);
    // 4 KiB NAPOT RW region at 0x1000 for S/U.
    cpu.csr_mut().pmpaddr[0] = (0x1000 >> 2) | (4096 / 8 - 1);
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    let code = [
        addi(1, 0, 0x200), // x1 = 0x200 (outside the PMP region)
        0x0000A103,        // LW x2, 0(x1) → load access fault
        0x00000073,
    ];
    for (i, insn) in code.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (0x1000 + i * 4) as u64)
            .expect("load binary");
    }
    cpu.set_pc(0x1000);
    cpu.set_priv_mode(csr::PRV_S);
    cpu.exec(16).unwrap();
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 5);
    assert_eq!(cpu.csr().mtval, 0x200);
}

// ── Cold FENCE.I flushes JIT-compiled code (C6) ──────────────────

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

/// With the default `hot_threshold=64`: phase 1 makes the target hot
/// (compiled), the host patches it, and phase 2 executes one cold FENCE.I
/// before re-entering the target. The patched code must run afterwards.
#[test]
fn cold_fence_i_invalidates_compiled_code_at_default_threshold() {
    // Phase 1 program:
    // 0x00: li t0, 100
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
    // Default hot_threshold (64) is left untouched.
    let load = |cpu: &mut RiscvCpu, addr: u64, insn: u32| {
        cpu.load_binary(&insn.to_le_bytes(), addr)
            .expect("load binary");
    };
    load(&mut cpu, 0x00, i_type(0x13, 5, 0, 0, 100));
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
        101,
        "100 loop + 1 verification call"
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

    // 103 means the patched (+2) code ran after the cold FENCE.I; 102 would
    // mean the stale compiled block (+1) survived.
    let counter = cpu.phys_read(0x1000, 4);
    assert_eq!(
        counter,
        103,
        "cold FENCE.I must invalidate the compiled target (pc=0x{:X}, a0={})",
        cpu.pc(),
        cpu.reg(10)
    );
}

// ── JIT / interpreter parity ───────────────────────────────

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
    let mut cpu = cpu_with(&[0x0180_000B, 0x0000_0073]);
    cpu.exec(10).unwrap();
    assert!(cpu.is_halted());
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
    let mut cpu = cpu_with_ram_type("test", 4096, 0, RiscvCpuType::RhetSimRv64Advanced);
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
    let mut cpu = cpu_with_ram_type("test", 4096, 0, RiscvCpuType::RhetSimRv64Advanced);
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

// ── JIT lowering parity: F/D, bitmanip and CMO ─────────────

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
        fp_op(0x20, 0, 20, 19, 0),  // fcvt.s.d f20, f19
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

#[test]
fn test_wfi_parks_until_enabled_interrupt() {
    let mut cpu = cpu_with(&[
        0x1050_0073, // wfi
        0x0010_0093, // addi x1, x0, 1
    ]);
    cpu.exec(1).unwrap();
    assert!(cpu.is_waiting_for_interrupt());
    assert_eq!(cpu.pc(), 0x8000_0004);

    // No enabled interrupt: stay parked.
    assert!(!cpu.wake_from_wfi());
    assert!(cpu.is_waiting_for_interrupt());

    // A locally enabled timer wakes the hart even with global MIE off.
    cpu.csr_mut().mie = csr::MIP_MTIP;
    cpu.csr_mut().mip = csr::MIP_MTIP;
    assert!(cpu.wake_from_wfi());
    assert!(!cpu.is_waiting_for_interrupt());

    cpu.exec(1).unwrap();
    assert_eq!(cpu.reg(1), 1);
}

#[test]
fn test_exec_stops_at_wfi_boundary() {
    let mut cpu = cpu_with(&[
        0x1050_0073, // wfi
        0x0010_0093, // addi x1, x0, 1
    ]);
    let ran = cpu.exec(10).unwrap();
    assert_eq!(ran, 1);
    assert_eq!(cpu.reg(1), 0);
    assert!(cpu.is_waiting_for_interrupt());

    // A direct exec resumes past WFI (WFI may be a NOP for such callers).
    cpu.exec(1).unwrap();
    assert_eq!(cpu.reg(1), 1);
}

#[test]
fn test_idle_time_advances_time_not_instret() {
    let mut cpu = cpu_with(&[0x1050_0073]); // wfi
    cpu.exec(1).unwrap();
    let retired = cpu.insn_count();
    let before = cpu.time();
    assert_eq!(before, retired);
    assert_eq!(cpu.csr().minstret, retired);

    cpu.advance_idle_time(1_000);
    assert_eq!(cpu.time(), before + 1_000);
    assert_eq!(cpu.insn_count(), retired);
    assert_eq!(cpu.csr().minstret, retired);
}

#[test]
fn test_sstc_deadline_advances_while_idle() {
    let mut cpu = cpu_with(&[0x1050_0073]); // wfi
    cpu.exec(1).unwrap();
    let deadline = cpu.time() + 500;
    cpu.csr_mut().stimecmp = deadline;
    cpu.csr_mut().sstc_active = true;
    cpu.csr_mut().mie = csr::MIP_STIP;

    assert!(!cpu.wake_from_wfi());
    cpu.advance_idle_time(500);
    assert!(cpu.wake_from_wfi());
    assert_ne!(cpu.csr().mip & csr::MIP_STIP, 0);
}

#[test]
fn test_wfi_traps_when_tw_set() {
    let mut cpu = cpu_with(&[0x1050_0073]); // wfi
    cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
    cpu.csr_mut().pmpcfg[0] = 0x1F; // NAPOT | R | W | X
    cpu.csr_mut().mtvec = 0x8000_0100;
    cpu.csr_mut().mstatus |= csr::MSTATUS_TW;
    cpu.set_priv_mode(csr::PRV_S);

    cpu.exec(1).unwrap();
    assert!(!cpu.is_waiting_for_interrupt());
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mepc, 0x8000_0000);
    assert_eq!(cpu.pc(), 0x8000_0100);
}

fn enable_vector(cpu: &mut RiscvCpu) {
    cpu.csr_mut().mstatus |= csr::MSTATUS_VS_INITIAL;
}

#[test]
fn test_vector_vsetvli_vmv_vse8() {
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x10008093, // addi x1, x1, 0x100
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5e03b0d7, // vmv.v.i v1, 7
        0x020080a7, // vse8.v v1, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(5), 16); // vl = VLMAX for e8/m1 at VLEN=128
    for i in 0..16 {
        assert_eq!(cpu.phys_read(0x8000_0100 + i, 1), 7);
    }
}

#[test]
fn test_vector_load_add_store() {
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0 (pc = base + 8)
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x02008087, // vle8.v v1, (x1)
        0x00a00193, // addi x3, x0, 10
        0x0211c157, // vadd.vx v2, v1, x3
        0x02010127, // vse8.v v2, (x2)
        0x00000073, // ecall
    ]);
    cpu.load_binary(
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        0x200,
    )
    .expect("load binary");
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0300 + i, 1), i + 11);
    }
}

#[test]
fn test_vector_mask_logic_and_reductions() {
    let mut cpu = vector_cpu(&[
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5e03b0d7, // vmv.v.i v1, 7
        0x66103157, // vmsne.vi v2, v1, 0  -> all ones
        0x6613b1d7, // vmsne.vi v3, v1, 7  -> all zeros
        0x6a21a257, // vmor.mm v4, v2, v3  -> all ones
        0x4248a557, // vfirst.m a0, v4      -> 0
        0x424825d7, // vcpop.m a1, v4       -> 16
        0x4238a657, // vfirst.m a2, v3      -> -1
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    assert_eq!(cpu.reg(5), 16);
    assert_eq!(cpu.reg(10), 0);
    assert_eq!(cpu.reg(11), 16);
    assert_eq!(cpu.reg(12), u64::MAX);
}

#[test]
fn test_vector_vmul_and_vredsum() {
    // OPMVV integer multiply and reduction (used by the nncase K230 CPU
    // kernels): vmul.vv multiplies element-wise; vredsum.vs writes
    // vd[0] = vs1[0] + sum(vs2[0..vl]).
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> x2 = base + 0x300
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5e0130d7, // vmv.v.i v1, 2
        0x5e01b157, // vmv.v.i v2, 3
        0x5e02b1d7, // vmv.v.i v3, 5
        0x961122d7, // vmul.vv v5, v1, v2
        0x0211a357, // vredsum.vs v6, v1, v3
        0x020082a7, // vse8.v v5, (x1)
        0x10008093, // addi x1, x1, 0x100 -> 0x300
        0x02008327, // vse8.v v6, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0200 + i, 1), 6);
    }
    // vs1[0] = 5, plus 16 elements of 2.
    assert_eq!(cpu.phys_read(0x8000_0300, 1), 37);
}

#[test]
fn test_vector_vid() {
    // vid.v v1 with e8/m1 stores the element index 0..15.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5208a0d7, // vid.v v1
        0x020080a7, // vse8.v v1, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0200 + i, 1), i);
    }
}

#[test]
fn test_vector_vmv1r() {
    // vid.v v1; vmv1r.v v2, v1; store v2 -> 0..15.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5208a0d7, // vid.v v1
        0x9e103157, // vmv1r.v v2, v1
        0x02008127, // vse8.v v2, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0200 + i, 1), i);
    }
}

#[test]
fn test_vector_fractional_lmul_vncvt() {
    // The libstdc++ locale widen table: e64 vid, then an mf2 vncvt to
    // e32.  vl for e32/mf2 is 2, so two 64-bit elements narrow to two
    // 32-bit elements.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x05807757, // vsetvli a4, zero, e64, m1, ta
        0x5208acd7, // vid.v v25
        0x9f903c57, // vmv1r.v v24, v25
        0x05707057, // vsetvli zero, zero, e32, mf2, ta
        0xb3804c57, // vncvt.x.x.w v24, v24
        0x0200ec27, // vse32.v v24, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    for i in 0..2u64 {
        let value = cpu.phys_read(0x8000_0200 + i * 4, 4);
        assert_eq!(value, i);
    }
}

#[test]
fn test_vector_segment_load_store() {
    // Load two interleaved byte fields with vlseg2e8.v, scatter the fields
    // with vse8.v, and store them back interleaved with vsseg2e8.v.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x30008093, // addi x1, x1, 0x300
        0x00000117, // auipc x2, 0
        0x37810113, // addi x2, x2, 0x378 -> x2 = 0x380
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x22008107, // vlseg2e8.v v2, (x1)
        0x22010127, // vsseg2e8.v v2, (x2)
        0x10008093, // addi x1, x1, 0x100 -> 0x400
        0x02008127, // vse8.v v2, (x1)
        0x08008093, // addi x1, x1, 0x80 -> 0x480
        0x020081a7, // vse8.v v3, (x1)
        0x00000073, // ecall
    ]);
    let data: Vec<u8> = (1..=32).collect();
    cpu.load_binary(&data, 0x300).expect("load binary");
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0300 + i, 1), i + 1);
        assert_eq!(cpu.phys_read(0x8000_0380 + i, 1), i + 1);
        assert_eq!(cpu.phys_read(0x8000_0400 + i, 1), 2 * i + 1);
        assert_eq!(cpu.phys_read(0x8000_0480 + i, 1), 2 * i + 2);
    }
}

#[test]
fn test_vector_vsetvl_forms() {
    let mut cpu = vector_cpu(&[
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x00800593, // addi a1, zero, 8
        0x05000613, // addi a2, zero, 0x50 (e32, m1, ta, mu)
        0x80c5f557, // vsetvl a0, a1, a2
        0xc5027357, // vsetivli t1, 4, e32, m1, ta, mu
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(5), 16);
    assert_eq!(cpu.reg(10), 4); // vsetvl: min(AVL=8, VLMAX=4)
    assert_eq!(cpu.reg(6), 4); // vsetivli uimm=4
    assert_eq!(cpu.csr().vtype, 0x50);
    assert_eq!(cpu.csr().vl, 4);
}

#[test]
fn test_vector_illegal_while_vs_off() {
    let mut cpu = vector_cpu(&[
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
    ]);
    cpu.csr_mut().mtvec = 0x8000_0100;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, 0x040072d7);
    assert_eq!(cpu.csr().mepc, 0x8000_0000);
    assert_eq!(cpu.pc(), 0x8000_0100);
}

#[test]
fn test_vector_requires_v_profile() {
    // A non-V profile traps even when VS is forced on.
    for raw in [
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x023100d7, // vadd.vv v1, v2, v3
    ] {
        let mut cpu = cpu_with(&[raw]);
        enable_vector(&mut cpu);
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "{raw:08x}");
        assert_eq!(cpu.csr().mtval, u64::from(raw), "{raw:08x}");
    }
}

#[test]
fn test_vector_csr_requires_v_profile() {
    let mut cpu = cpu_with(&[
        0xc20022f3, // csrr t0, vl
    ]);
    enable_vector(&mut cpu);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, 0xc20022f3);
}

#[test]
fn test_non_vector_profile_ignores_vs_writes() {
    let mut cpu = cpu_with(&[]);
    assert_eq!(cpu.csr().misa & (1 << 21), 0);
    cpu.csr_mut().write(csr::MSTATUS, csr::MSTATUS_VS_INITIAL);
    assert_eq!(cpu.csr().mstatus & csr::MSTATUS_VS_MASK, 0);
    cpu.csr_mut().write(csr::SSTATUS, csr::MSTATUS_VS_INITIAL);
    assert_eq!(cpu.csr().mstatus & csr::MSTATUS_VS_MASK, 0);
}

#[test]
fn test_vector_profile_accepts_vs_writes() {
    let mut cpu = vector_cpu(&[]);
    assert_ne!(cpu.csr().misa & (1 << 21), 0);
    cpu.csr_mut().write(csr::MSTATUS, csr::MSTATUS_VS_INITIAL);
    assert_eq!(
        cpu.csr().mstatus & csr::MSTATUS_VS_MASK,
        csr::MSTATUS_VS_INITIAL
    );
}

#[test]
fn test_vector_rejects_reserved_operand_classes() {
    for raw in [
        vector_alu_word(0x02, 3, 1, 2, 3), // vsub.vi (does not exist)
        vector_alu_word(0x03, 0, 1, 2, 3), // vrsub.vv (does not exist)
        vector_alu_word(0x24, 3, 1, 2, 3), // vmulhu.vi (does not exist)
        vector_alu_word(0x28, 2, 1, 2, 3), // vsrl with an OPMVV funct3
        vector_alu_word(0x17, 6, 1, 2, 3), // vmerge with an OPMVX funct3
        vector_alu_word(0x21, 3, 1, 3, 4), // vdiv.vi (does not exist)
        vector_alu_word(0x39, 2, 1, 2, 3), // reserved (vwmulsu is 0x3a)
    ] {
        expect_vector_trap(&[raw]);
    }
}

#[test]
fn test_vector_selector_fields_are_checked() {
    // Reserved vs1 selector for the 0x14 group.
    expect_vector_trap(&[vector_alu_word(0x14, 2, 1, 8, 15)]);
    // vid.v must be unmasked.
    expect_vector_trap(&[vector_alu_word(0x14, 2, 0, 8, 17)]);
    // vmvNr.v requires vm=1.
    expect_vector_trap(&[vector_alu_word(0x27, 3, 0, 1, 0)]);
    // Gathers may be masked but the destination may not alias the data
    // or (for .vv) the index register.
    expect_vector_trap(&[vector_alu_word(0x0C, 0, 1, 11, 4)]);
    expect_vector_trap(&[vector_alu_word(0x0C, 0, 0, 3, 11)]);
    // Slide forms are maskable but may not write v0; the up variants
    // may not alias vd and vs2.
    expect_vector_trap(&[vector_alu_word_rd(0x0E, 3, 0, 0, 3, 2)]);
    expect_vector_trap(&[vector_alu_word(0x0E, 3, 1, 11, 2)]);
    expect_vector_trap(&[vector_alu_word(0x0E, 6, 1, 11, 1)]);
    expect_vector_trap(&[vector_alu_word_rd(0x0E, 5, 0, 0, 2, 1)]);
}

#[test]
fn test_vector_traps_unknown_encoding_with_vl_zero() {
    let unknown = vector_alu_word(0x39, 2, 1, 2, 3); // reserved encoding
    let insns = [
        0xc00072d7, // vsetivli t0, 0, e8, m1, ta, mu -> vl = 0
        unknown,
    ];
    let mut cpu = vector_cpu(&insns);
    enable_vector(&mut cpu);
    cpu.exec(2).unwrap();
    assert_eq!(cpu.csr().vl, 0);
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(unknown));
}

#[test]
fn test_vector_supported_encoding_with_vl_zero() {
    let vid = vector_alu_word(0x14, 2, 1, 8, 17);
    let insns = [0xc00072d7, vid]; // vsetivli with AVL=0, then vid.v
    let mut cpu = vector_cpu(&insns);
    enable_vector(&mut cpu);
    cpu.exec(2).unwrap();
    assert_ne!(cpu.csr().mcause, 2);
    assert_eq!(cpu.pc(), 0x8000_0008);
}

#[test]
fn test_vector_rejects_unsupported_load_store_forms() {
    // Whole-register store with vm=0.
    expect_vector_trap(&[vector_mem_word(0x27, 6, 0, 0, 0x08, 0, 5)]);
    // Indexed segment (nf != 0) is not modelled yet.
    expect_vector_trap(&[vector_mem_word(0x07, 6, 1, 0, 2, 1, 5)]);
    // Fault-only-first store (sumop 0x10 on a store).
    expect_vector_trap(&[vector_mem_word(0x27, 6, 0, 0, 0x10, 0, 5)]);
}

#[test]
fn test_vector_rejects_invalid_whole_register_forms() {
    // nf must be 0/1/3/7.
    expect_vector_trap(&[vector_mem_word(0x07, 6, 0, 1, 0x08, 2, 5)]);
    // vlm/vsm are unmasked e8 forms.
    expect_vector_trap(&[vector_mem_word(0x07, 0, 0, 0, 0x0B, 0, 5)]);
    expect_vector_trap(&[vector_mem_word(0x07, 6, 0, 1, 0x0B, 0, 5)]);
}

#[test]
fn test_vector_whole_register_moves_ignore_lmul() {
    // e64/m1 is set, but vl4re32/vs4r transfer four whole registers
    // (4 * 16 bytes) regardless of SEW/LMUL.
    let load = vector_mem_word(0x07, 6, 0, 1, 0x08, 3, 1); // vl4re32.v v8, (x1)
    let store = vector_mem_word(0x27, 6, 0, 1, 0x08, 3, 2); // vs4r.v v8, (x2)
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        0x05807757, // vsetvli a4, zero, e64, m1, ta
        load, store, 0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    for i in 0..64u64 {
        cpu.phys_write(0x8000_0200 + i, 1, (i * 7 + 1) & 0xff);
    }
    cpu.exec(8).unwrap();
    for i in 0..64u64 {
        assert_eq!(
            cpu.phys_read(0x8000_0300 + i, 1),
            (i * 7 + 1) & 0xff,
            "byte {i}"
        );
    }
    // The group spans v8..v11.
    assert_eq!(cpu.vreg_read_byte(8, 0), 1);
    assert_eq!(cpu.vreg_read_byte(11, 15), ((63 * 7 + 1) & 0xff) as u8);
}

#[test]
fn test_vector_mask_register_moves() {
    let load = vector_mem_word(0x07, 0, 0, 1, 0x0B, 0, 1); // vlm.v v8, (x1)
    let store = vector_mem_word(0x27, 0, 0, 1, 0x0B, 0, 2); // vsm.v v8, (x2)
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        load, store, 0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    for i in 0..16u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 0xA0 + i);
    }
    cpu.exec(7).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0300 + i, 1), 0xA0 + i, "byte {i}");
    }
    assert_eq!(cpu.vreg_read_byte(8, 0), 0xA0);
    assert_eq!(cpu.vreg_read_byte(8, 15), 0xAF);
}

#[test]
fn test_vector_viota() {
    let mut cpu = vector_cpu(&[vector_alu_word(0x14, 2, 1, 2, 16)]); // viota.m v11, v2
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 8;
    for i in [1u64, 3, 5] {
        cpu.vmask_set(2, i);
    }
    cpu.exec(1).unwrap();
    for (i, expect) in [0u64, 0, 1, 1, 2, 2, 3, 3].iter().enumerate() {
        assert_eq!(cpu.vreg_read_elem(11, i as u64, 1), *expect, "i={i}");
    }
}

#[test]
fn test_vector_vrgather() {
    let mut cpu = vector_cpu(&[vector_alu_word(0x0C, 0, 1, 3, 4)]); // vrgather.vv v11, v3, v4
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1 (VLMAX = 16)
    cpu.csr_mut().vl = 4;
    for (i, value) in [10u64, 20, 30, 40].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    for (i, index) in [0u64, 2, 16, 1].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 1, *index);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 10);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 30);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 20);
}

#[test]
fn test_vector_vslide() {
    // vslidedown.vx v11, v3, x5 with offset 2.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 4, 1, 3, 5)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[5] = 2;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 3);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0);

    // vslideup.vx v11, v3, x5 leaves the low elements undisturbed.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 4, 1, 3, 5)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    cpu.regs[5] = 2;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    for i in 0..4u64 {
        cpu.vreg_write_elem(11, i, 1, 0xFF);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xFF);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xFF);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 1);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 2);
}

/// Run an OPMVV `vv` binary op on e8/m1 with vd=v11, vs2=v3, vs1=v4.
fn run_vector_binary(funct6: u32, lhs: [u64; 4], rhs: [u64; 4]) -> [u64; 4] {
    let mut cpu = vector_cpu(&[vector_alu_word(funct6, 2, 1, 3, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for i in 0..4u64 {
        cpu.vreg_write_elem(3, i, 1, lhs[i as usize]);
        cpu.vreg_write_elem(4, i, 1, rhs[i as usize]);
    }
    cpu.exec(1).unwrap();
    [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i as u64, 1))
}

#[test]
fn test_vector_div_rem() {
    // Unsigned division/remainder, including division by zero.
    assert_eq!(
        run_vector_binary(0x20, [100, 7, 255, 8], [7, 0, 1, 2]),
        [14, 255, 255, 4]
    );
    assert_eq!(
        run_vector_binary(0x22, [100, 7, 255, 8], [7, 0, 1, 3]),
        [2, 7, 0, 2]
    );
    // Signed division: INT_MIN / -1 overflows to INT_MIN, division by
    // zero gives -1, and the quotient truncates toward zero.
    assert_eq!(
        run_vector_binary(0x21, [0x80, 0xFD, 7, 0xF9], [0xFF, 2, 0, 2]),
        [0x80, 0xFF, 0xFF, 0xFD]
    );
    // Signed remainder follows the dividend; INT_MIN % -1 is 0.
    assert_eq!(
        run_vector_binary(0x23, [0x80, 7, 0xF9, 0xFB], [0xFF, 0, 2, 2]),
        [0, 7, 0xFF, 0xFF]
    );
}

#[test]
fn test_vector_strided_segments() {
    let load = vector_mem_word(0x07, 0, 2, 1, 5, 1, 1); // vlsseg2e8.v v8, (x1), x5
    let store = vector_mem_word(0x27, 0, 2, 1, 5, 1, 2); // vssseg2e8.v v8, (x2), x5
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        load, store, 0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[5] = 4;
    for i in 0..8u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 10 + i);
    }
    cpu.exec(6).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 10);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 14);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 11);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 15);
    assert_eq!(cpu.phys_read(0x8000_0300, 1), 10);
    assert_eq!(cpu.phys_read(0x8000_0301, 1), 11);
    assert_eq!(cpu.phys_read(0x8000_0304, 1), 14);
    assert_eq!(cpu.phys_read(0x8000_0305, 1), 15);
}

#[test]
fn test_vector_indexed_load_store() {
    // vluxei8.v v11, (x1), v3 with indices 0,2,4,6.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        vector_mem_word(0x07, 0, 1, 1, 3, 0, 1),
    ]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for i in 0..64u64 {
        cpu.phys_write(0x8000_0200 + i, 1, (i * 3 + 1) & 0xff);
    }
    for (i, index) in [0u64, 2, 4, 6].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *index);
    }
    cpu.exec(3).unwrap();
    for i in 0..4u64 {
        assert_eq!(
            cpu.vreg_read_elem(8, i, 1),
            (i * 2 * 3 + 1) & 0xff,
            "index {i}"
        );
    }

    // vsuxei16.v v11, (x2), v3.
    let mut cpu = vector_cpu(&[
        0x00000117, // auipc x2, 0
        0x30010113, // addi x2, x2, 0x300
        vector_mem_word(0x27, 5, 1, 1, 3, 0, 2),
    ]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(8, 0, 2, 0x1111);
    cpu.vreg_write_elem(8, 1, 2, 0x2222);
    cpu.vreg_write_elem(3, 0, 2, 0);
    cpu.vreg_write_elem(3, 1, 2, 4);
    cpu.exec(3).unwrap();
    assert_eq!(cpu.phys_read(0x8000_0300, 2), 0x1111);
    assert_eq!(cpu.phys_read(0x8000_0304, 2), 0x2222);
}

#[test]
fn test_vector_widening_add_sub_mul() {
    // e8 -> e16; vd=v2, vs2=v4, vs1=v6.
    let run = |raw: u32| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.vreg_write_elem(4, 0, 1, 0x80);
        cpu.vreg_write_elem(4, 1, 1, 0xFF);
        cpu.vreg_write_elem(6, 0, 1, 1);
        cpu.vreg_write_elem(6, 1, 1, 2);
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(2, 0, 2), cpu.vreg_read_elem(2, 1, 2)]
    };
    assert_eq!(run(0xc2432157), [0x0081, 0x0101]); // vwaddu.vv
    assert_eq!(run(0xc6432157), [0xFF81, 0x0001]); // vwadd.vv
    assert_eq!(run(0xce432157), [0xFF7F, 0xFFFD]); // vwsub.vv
    assert_eq!(run(0xee432157), [0xFF80, 0xFFFE]); // vwmul.vv
}

#[test]
fn test_vector_widening_accumulate() {
    let mut cpu = vector_cpu(&[0xf6456157]); // vwmacc.vx v2, a0, v4
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[10] = 3;
    cpu.vreg_write_elem(4, 0, 1, 2);
    cpu.vreg_write_elem(4, 1, 1, 0xFF);
    cpu.vreg_write_elem(2, 0, 2, 10);
    cpu.vreg_write_elem(2, 1, 2, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(2, 0, 2), 16);
    assert_eq!(cpu.vreg_read_elem(2, 1, 2), 0xFFFD);
}

#[test]
fn test_vector_widening_wv_operand_order() {
    // .wv reads vs2 at 2*SEW and vs1 at SEW; the old code had them
    // reversed and treated the wv add forms as subtractions.
    let run = |funct6: u32| -> [u64; 2] {
        let raw = vector_alu_word(funct6, 2, 1, 4, 6);
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.vreg_write_elem(4, 0, 2, 0x0100);
        cpu.vreg_write_elem(4, 1, 2, 0x00FF);
        cpu.vreg_write_elem(6, 0, 1, 0x20);
        cpu.vreg_write_elem(6, 1, 1, 0x02);
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 2), cpu.vreg_read_elem(11, 1, 2)]
    };
    assert_eq!(run(0x34), [0x0120, 0x0101]); // vwaddu.wv
    assert_eq!(run(0x35), [0x0120, 0x0101]); // vwadd.wv
    assert_eq!(run(0x36), [0x00E0, 0x00FD]); // vwsubu.wv
}

#[test]
fn test_vector_widening_mixed_sign() {
    // vwmaccsu.vv: unsigned vs2 x signed vs1.
    let raw = vector_alu_word(0x3F, 2, 1, 4, 6);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(4, 0, 1, 0xFF);
    cpu.vreg_write_elem(6, 0, 1, 0x02);
    cpu.vreg_write_elem(11, 0, 2, 10);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 520);

    // vwmaccus.vx: signed vs2 x unsigned rs1.
    let raw = vector_alu_word(0x3E, 6, 1, 4, 10);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 1;
    cpu.regs[10] = 0xFF;
    cpu.vreg_write_elem(4, 0, 1, 0xFF);
    cpu.vreg_write_elem(11, 0, 2, 300);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 45);

    // vwmaccus has no .vv form.
    expect_vector_trap(&[vector_alu_word(0x3E, 2, 1, 4, 6)]);
}

#[test]
fn test_vector_widening_rejects_reserved_el_en() {
    // SEW=64 widening would need a 128-bit destination element (ELEN=64).
    let raw = vector_alu_word(0x30, 2, 1, 4, 6);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // EMUL = 2*LMUL must not exceed 8.
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 3; // e8, m8
    cpu.csr_mut().vl = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_reduction_traps_on_vstart() {
    let raw = vector_alu_word(0x00, 2, 1, 4, 6); // vredsum.vs
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_zext_and_sext() {
    // e16 destination, e8 source: vzext.vf2 v1, v2.
    let mut cpu = vector_cpu(&[0x4a2320d7]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [0x7Fu64, 0x80, 0xFF, 0x01].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(1, 0, 2), 0x007F);
    assert_eq!(cpu.vreg_read_elem(1, 1, 2), 0x0080);
    assert_eq!(cpu.vreg_read_elem(1, 2, 2), 0x00FF);

    // vsext.vf2 v3, v4.
    let mut cpu = vector_cpu(&[0x4a43a1d7]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08;
    cpu.csr_mut().vl = 4;
    for (i, value) in [0x7Fu64, 0x80, 0xFF, 0x01].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(3, 0, 2), 0x007F);
    assert_eq!(cpu.vreg_read_elem(3, 1, 2), 0xFF80);
    assert_eq!(cpu.vreg_read_elem(3, 2, 2), 0xFFFF);
}

#[test]
fn test_vector_rejects_invalid_vzext_forms() {
    // Reserved selector (vs1=1).
    expect_vector_trap(&[vector_alu_word(0x12, 2, 1, 2, 1)]);
    // vzext.vf2 with e8 has a 4-bit source element; reserved.
    let mut cpu = vector_cpu(&[0x4a2320d7]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, 0x4a2320d7);
}

#[test]
fn test_vector_supported_loads_still_execute() {
    // vle32.v v0, (x1) with vl=0 touches no memory and must not trap.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 6, 0, 0, 0, 0, 1)]);
    enable_vector(&mut cpu);
    cpu.exec(1).unwrap();
    assert_ne!(cpu.csr().mcause, 2);
}

// ── Vector floating-point ────────────────────────────────

fn enable_fp_vector(cpu: &mut RiscvCpu) {
    cpu.csr_mut().mstatus |= csr::MSTATUS_VS_INITIAL | csr::MSTATUS_FS_INITIAL;
}

/// Fresh e32/m1 CPU with one vector FP instruction and FS enabled.
fn fp32_cpu(raw: u32) -> RiscvCpu {
    let mut cpu = vector_cpu(&[raw]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32, m1 -> VLMAX 4
    cpu.csr_mut().vl = 4;
    cpu
}

fn write_f32_vec(cpu: &mut RiscvCpu, reg: u8, values: &[f32]) {
    for (i, value) in values.iter().enumerate() {
        cpu.vreg_write_elem(reg, i as u64, 4, u64::from(value.to_bits()));
    }
}

fn read_f32_vec(cpu: &RiscvCpu, reg: u8, lanes: u64) -> Vec<f32> {
    (0..lanes)
        .map(|i| f32::from_bits(cpu.vreg_read_elem(reg, i, 4) as u32))
        .collect()
}

#[test]
fn test_vector_fp_requires_mstatus_fs() {
    let raw = vector_alu_word(0x00, 1, 1, 2, 3); // vfadd.vv
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu); // VS on, FS still Off
    cpu.csr_mut().vtype = 0x10;
    cpu.csr_mut().vl = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_fp_arithmetic() {
    let run = |raw: u32| -> Vec<f32> {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
        write_f32_vec(&mut cpu, 3, &[4.0, 3.0, 2.0, 1.0]);
        cpu.exec(1).unwrap();
        read_f32_vec(&cpu, 11, 4)
    };
    assert_eq!(run(vector_alu_word(0x00, 1, 1, 2, 3)), vec![5.0; 4]); // vfadd.vv
    assert_eq!(
        run(vector_alu_word(0x02, 1, 1, 2, 3)),
        vec![-3.0, -1.0, 1.0, 3.0]
    ); // vfsub.vv
    assert_eq!(
        run(vector_alu_word(0x24, 1, 1, 2, 3)),
        vec![4.0, 6.0, 6.0, 4.0]
    ); // vfmul.vv
    assert_eq!(
        run(vector_alu_word(0x20, 1, 1, 2, 3)),
        vec![0.25, 2.0 / 3.0, 1.5, 4.0]
    ); // vfdiv.vv

    // .vf forms: vfrsub uses scalar - vs2, vfrdiv uses scalar / vs2.
    let mut cpu = fp32_cpu(vector_alu_word(0x27, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 10.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![9.0, 8.0, 7.0, 6.0]);

    let mut cpu = fp32_cpu(vector_alu_word(0x21, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 4.0, 5.0]);
    cpu.set_fp32(1, 20.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![20.0, 10.0, 5.0, 4.0]);
}

#[test]
fn test_vector_fp_64bit_arithmetic() {
    let raw = vector_alu_word(0x24, 1, 1, 2, 3); // vfmul.vv e64
    let mut cpu = vector_cpu(&[raw]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1 -> VLMAX 2
    cpu.csr_mut().vl = 2;
    for (i, value) in [1.5f64, -2.5].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 8, value.to_bits());
    }
    for (i, value) in [2.0f64, 4.0].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 8, value.to_bits());
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 3.0f64.to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-10.0f64).to_bits());
}

#[test]
fn test_vector_fp_minmax_nan_and_zero() {
    let canonical = u64::from(fp_math::CANONICAL_F32);
    let qnan = 0x7FC0_0000u32;
    let snan = 0x7F80_0001u32;
    let run = |raw: u32| -> (Vec<u32>, u32) {
        let mut cpu = fp32_cpu(raw);
        for (i, value) in [qnan, snan, (-0.0f32).to_bits(), 1.0f32.to_bits()]
            .iter()
            .enumerate()
        {
            cpu.vreg_write_elem(2, i as u64, 4, u64::from(*value));
        }
        for (i, value) in [2.0f32.to_bits(), 2.0f32.to_bits(), 0, qnan]
            .iter()
            .enumerate()
        {
            cpu.vreg_write_elem(3, i as u64, 4, u64::from(*value));
        }
        cpu.exec(1).unwrap();
        let lanes = (0..4)
            .map(|i| cpu.vreg_read_elem(11, i, 4) as u32)
            .collect();
        (lanes, cpu.csr().fcsr & fp_math::FFLAG_NV)
    };
    let (min, flags) = run(vector_alu_word(0x04, 1, 1, 2, 3)); // vfmin.vv
    assert_eq!(min[0], 2.0f32.to_bits());
    assert_eq!(min[1], 2.0f32.to_bits());
    assert_eq!(min[2], (-0.0f32).to_bits());
    assert_eq!(min[3], 1.0f32.to_bits());
    assert_eq!(flags, fp_math::FFLAG_NV);

    let (max, flags) = run(vector_alu_word(0x06, 1, 1, 2, 3)); // vfmax.vv
    assert_eq!(max[0], 2.0f32.to_bits());
    assert_eq!(max[1], 2.0f32.to_bits());
    assert_eq!(max[2], 0);
    assert_eq!(max[3], 1.0f32.to_bits());
    assert_eq!(flags, fp_math::FFLAG_NV);

    // Two NaNs produce the canonical NaN.
    let mut cpu = fp32_cpu(vector_alu_word(0x04, 1, 1, 2, 3));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 4, u64::from(qnan));
    cpu.vreg_write_elem(3, 0, 4, u64::from(qnan));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), canonical);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, 0);
}

#[test]
fn test_vector_fp_sgnj() {
    let run = |funct6: u32| -> Vec<u32> {
        let mut cpu = fp32_cpu(vector_alu_word(funct6, 1, 1, 2, 3));
        write_f32_vec(&mut cpu, 2, &[-2.0, 2.0, -0.0, 3.0]);
        write_f32_vec(&mut cpu, 3, &[1.0, -1.0, 1.0, -1.0]);
        cpu.exec(1).unwrap();
        (0..4)
            .map(|i| cpu.vreg_read_elem(11, i, 4) as u32)
            .collect()
    };
    assert_eq!(
        run(0x08),
        [
            2.0f32.to_bits(),
            (-2.0f32).to_bits(),
            0,
            (-3.0f32).to_bits()
        ]
    ); // vfsgnj: sign from vs1
    assert_eq!(
        run(0x09),
        [
            (-2.0f32).to_bits(),
            2.0f32.to_bits(),
            (-0.0f32).to_bits(),
            3.0f32.to_bits()
        ]
    ); // vfsgnjn
    assert_eq!(
        run(0x0A),
        [
            (-2.0f32).to_bits(),
            (-2.0f32).to_bits(),
            (-0.0f32).to_bits(),
            (-3.0f32).to_bits()
        ]
    ); // vfsgnjx
}

#[test]
fn test_vector_fp_sqrt_and_class() {
    // vfsqrt.v: sqrt(-1) yields the canonical NaN and raises NV.
    let mut cpu = fp32_cpu(vector_alu_word(0x13, 1, 1, 2, 0));
    write_f32_vec(&mut cpu, 2, &[4.0, -1.0, 0.0, -0.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(2.0f32.to_bits()));
    assert_eq!(
        cpu.vreg_read_elem(11, 1, 4),
        u64::from(fp_math::CANONICAL_F32)
    );
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), u64::from((-0.0f32).to_bits()));
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);

    // vfclass.v over each encoding class.
    let raw = vector_alu_word(0x13, 1, 1, 2, 16);
    let mut cpu = vector_cpu(&[raw]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x11; // e32, m2 -> VLMAX 8
    cpu.csr_mut().vl = 8;
    let values: [u32; 8] = [
        0,
        0x8000_0000, // +0, -0
        0x7F80_0000,
        0xFF80_0000, // +inf, -inf
        0x7F80_0001,
        0x7FC0_0000, // sNaN, qNaN
        0x0000_0001,
        0x3F80_0000, // positive subnormal, 1.0
    ];
    for (i, value) in values.iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 4, u64::from(*value));
    }
    cpu.exec(1).unwrap();
    let expected = [
        1 << 4,
        1 << 3,
        1 << 7,
        1 << 0,
        1 << 8,
        1 << 9,
        1 << 5,
        1 << 6,
    ];
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(cpu.vreg_read_elem(11, i as u64, 4), *want, "lane {i}");
    }
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, 0);
}

#[test]
fn test_vector_fp_compares() {
    let run = |raw: u32| -> (Vec<bool>, u32) {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[2.0, f32::NAN, -0.0, 3.0]);
        cpu.set_fp32(1, 2.0);
        cpu.exec(1).unwrap();
        let bits = (0..4).map(|i| cpu.vreg_mask_bit(11, i)).collect();
        (bits, cpu.csr().fcsr & fp_math::FFLAG_NV)
    };
    let (eq, flags) = run(vector_alu_word(0x18, 5, 1, 2, 1));
    assert_eq!(eq, [true, false, false, false]);
    assert_eq!(flags, 0); // quiet NaN does not raise on vmfeq
    let (ne, flags) = run(vector_alu_word(0x1C, 5, 1, 2, 1));
    assert_eq!(ne, [false, true, true, true]);
    assert_eq!(flags, 0);
    let (le, flags) = run(vector_alu_word(0x19, 5, 1, 2, 1));
    assert_eq!(le, [true, false, true, false]);
    assert_eq!(flags, fp_math::FFLAG_NV);
    let (lt, flags) = run(vector_alu_word(0x1B, 5, 1, 2, 1));
    assert_eq!(lt, [false, false, true, false]);
    assert_eq!(flags, fp_math::FFLAG_NV);
    let (gt, flags) = run(vector_alu_word(0x1D, 5, 1, 2, 1));
    assert_eq!(gt, [false, false, false, true]);
    assert_eq!(flags, fp_math::FFLAG_NV);
    let (ge, flags) = run(vector_alu_word(0x1F, 5, 1, 2, 1));
    assert_eq!(ge, [true, false, false, true]);
    assert_eq!(flags, fp_math::FFLAG_NV);

    // A signaling NaN raises invalid even for vmfeq.
    let mut cpu = fp32_cpu(vector_alu_word(0x18, 5, 1, 2, 1));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 4, u64::from(0x7F80_0001u32));
    cpu.set_fp32(1, 2.0);
    cpu.exec(1).unwrap();
    assert!(!cpu.vreg_mask_bit(11, 0));
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);
}

#[test]
fn test_vector_fp_moves_merge_and_slides() {
    // vfmv.f.s a1, v2: element 0 is NaN-boxed into the integer register.
    let mut cpu = fp32_cpu(vector_alu_word(0x10, 1, 1, 2, 0));
    cpu.csr_mut().vl = 1;
    write_f32_vec(&mut cpu, 2, &[1.5]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.reg(11), 0xFFFF_FFFF_3FC0_0000);

    // vfmv.s.f v11, f1 writes element 0 only.
    let mut cpu = fp32_cpu(vector_alu_word(0x10, 5, 1, 0, 1));
    cpu.vreg_write_elem(11, 1, 4, 0xDEAD);
    cpu.set_fp32(1, 2.5);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(2.5f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0xDEAD);

    // vfmv.v.f broadcasts, vfmerge picks by v0.
    let mut cpu = fp32_cpu(vector_alu_word(0x17, 5, 1, 0, 1));
    cpu.set_fp32(1, 2.5);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![2.5; 4]);

    let mut cpu = fp32_cpu(vector_alu_word(0x17, 5, 0, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 9.0);
    cpu.vmask_set(0, 0);
    cpu.vmask_set(0, 2);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![9.0, 2.0, 9.0, 4.0]);

    // vfslide1up/down with the scalar entering at the boundary.
    let mut cpu = fp32_cpu(vector_alu_word(0x0E, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 9.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![9.0, 1.0, 2.0, 3.0]);

    let mut cpu = fp32_cpu(vector_alu_word(0x0F, 5, 1, 2, 1));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.set_fp32(1, 9.0);
    cpu.exec(1).unwrap();
    assert_eq!(read_f32_vec(&cpu, 11, 4), vec![2.0, 3.0, 4.0, 9.0]);
}

#[test]
fn test_vector_fp_fma_operand_order() {
    // vd=5, vs2=2, scalar=3 distinguishes the madd (vd*vs1+vs2) and
    // macc (vs1*vs2+vd) families and the four sign combinations.
    let expected: [(u32, f32); 8] = [
        (0x28, 17.0),  // vfmadd:   5*3 + 2
        (0x29, -17.0), // vfnmadd: -(5*3) - 2
        (0x2A, 13.0),  // vfmsub:   5*3 - 2
        (0x2B, -13.0), // vfnmsub: -(5*3) + 2
        (0x2C, 11.0),  // vfmacc:   3*2 + 5
        (0x2D, -11.0), // vfnmacc: -(3*2) - 5
        (0x2E, 1.0),   // vfmsac:   3*2 - 5
        (0x2F, -1.0),  // vfnmsac: -(3*2) + 5
    ];
    for (funct6, want) in expected {
        let mut cpu = fp32_cpu(vector_alu_word(funct6, 5, 1, 2, 1));
        cpu.csr_mut().vl = 1;
        cpu.vreg_write_elem(11, 0, 4, u64::from(5.0f32.to_bits()));
        cpu.vreg_write_elem(2, 0, 4, u64::from(2.0f32.to_bits()));
        cpu.set_fp32(1, 3.0);
        cpu.exec(1).unwrap();
        assert_eq!(
            cpu.vreg_read_elem(11, 0, 4),
            u64::from(want.to_bits()),
            "funct6=0x{funct6:02x}"
        );
    }
}

#[test]
fn test_vector_fp_reductions() {
    let run = |raw: u32, masked: bool| -> f32 {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
        cpu.vreg_write_elem(3, 0, 4, u64::from(10.0f32.to_bits()));
        write_f32_vec(&mut cpu, 11, &[0.0; 4]);
        if masked {
            cpu.vmask_set(0, 0);
            cpu.vmask_set(0, 2);
        }
        cpu.exec(1).unwrap();
        f32::from_bits(cpu.vreg_read_elem(11, 0, 4) as u32)
    };
    assert_eq!(run(vector_alu_word(0x01, 1, 1, 2, 3), false), 20.0); // vfredusum
    assert_eq!(run(vector_alu_word(0x03, 1, 1, 2, 3), false), 20.0); // vfredosum
    assert_eq!(run(vector_alu_word(0x05, 1, 1, 2, 3), false), 1.0); // vfredmin
    assert_eq!(run(vector_alu_word(0x07, 1, 1, 2, 3), false), 10.0); // vfredmax
    assert_eq!(run(vector_alu_word(0x01, 1, 0, 2, 3), true), 14.0); // masked sum

    // vl=0 leaves vd[0] untouched.
    let raw = vector_alu_word(0x01, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vl = 0;
    cpu.vreg_write_elem(11, 0, 4, 0xDEAD_BEEF);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0xDEAD_BEEF);

    // An all-masked sum canonicalizes a NaN accumulator.
    let raw = vector_alu_word(0x01, 1, 0, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.vreg_write_elem(3, 0, 4, u64::from(0x7FC0_0000u32));
    cpu.exec(1).unwrap();
    assert_eq!(
        cpu.vreg_read_elem(11, 0, 4),
        u64::from(fp_math::CANONICAL_F32)
    );

    // Reductions cannot be restarted from a non-zero vstart.
    let raw = vector_alu_word(0x01, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_fp_reserved_encodings_trap() {
    // vfrec7.vf/vfrsqrt7 are deferred until the reciprocal tables land.
    expect_vector_trap(&[vector_alu_word(0x13, 1, 1, 2, 5)]);
    expect_vector_trap(&[vector_alu_word(0x13, 1, 1, 2, 4)]);
    // Unknown funct6 in the FP operand class.
    expect_vector_trap(&[vector_alu_word(0x14, 1, 1, 2, 0)]);
    // vfmv.f.s and vfmv.s.f are fixed unmasked forms.
    expect_vector_trap(&[vector_alu_word(0x10, 1, 0, 2, 0)]);
    expect_vector_trap(&[vector_alu_word(0x17, 5, 1, 2, 1)]);

    // FP16 is outside the profile: a legal vfadd encoding still traps
    // at SEW=16 (and at SEW=8) once FS is on.
    for vtype in [0u64, 0x08] {
        let raw = vector_alu_word(0x00, 1, 1, 2, 3);
        let mut cpu = fp32_cpu(raw);
        cpu.csr_mut().vtype = vtype;
        cpu.csr_mut().vl = 0;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "vtype={vtype}");
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }
}

// ── Vector FP conversions and widening ───────────────────

fn write_f64_vec(cpu: &mut RiscvCpu, reg: u8, values: &[f64]) {
    for (i, value) in values.iter().enumerate() {
        cpu.vreg_write_elem(reg, i as u64, 8, value.to_bits());
    }
}

fn read_f64_vec(cpu: &RiscvCpu, reg: u8, lanes: u64) -> Vec<f64> {
    (0..lanes)
        .map(|i| f64::from_bits(cpu.vreg_read_elem(reg, i, 8)))
        .collect()
}

#[test]
fn test_vector_fp_convert_same_width() {
    // vfcvt.x.f.v (selector 1) with RNE and saturation.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 1));
    cpu.csr_mut().vl = 4;
    write_f32_vec(&mut cpu, 2, &[2.5, -2.5, f32::NAN, 3.0e9]);
    cpu.exec(1).unwrap();
    let expect = [
        (2i64) as u64,
        u64::from((-2i32) as u32),
        i32::MAX as u64,
        i32::MAX as u64,
    ];
    for (i, want) in expect.iter().enumerate() {
        assert_eq!(cpu.vreg_read_elem(11, i as u64, 4), *want, "lane {i}");
    }
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);

    // vfcvt.xu.f.v: a negative fraction that rounds to -0 is inexact,
    // not invalid; -1.5 rounds to -2 and saturates.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 0));
    cpu.csr_mut().vl = 3;
    write_f32_vec(&mut cpu, 2, &[-0.5, -1.5, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 4);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);

    // vfcvt.rtz.x.f.v truncates toward zero.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 7));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[2.9, -2.9]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from((-2i32) as u32));

    // vfcvt.f.x.v / vfcvt.f.xu.v.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 4, (-3i64) as u64);
    cpu.vreg_write_elem(2, 1, 4, 7);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from((-3.0f32).to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from(7.0f32.to_bits()));

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 2));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 4, u64::from(u32::MAX));
    cpu.exec(1).unwrap();
    assert_eq!(
        cpu.vreg_read_elem(11, 0, 4),
        u64::from(4_294_967_296.0f32.to_bits())
    );
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);

    // 64-bit conversions: i64 max -> f64 is imprecise by one.
    let mut cpu = vector_cpu(&[vector_alu_word(0x12, 1, 1, 2, 3)]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, i64::MAX as u64);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 2f64.powi(63).to_bits());
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);
}

#[test]
fn test_vector_fp_widening_conversions() {
    // vfwcvt.f.f.v: f32 -> f64, canonical NaNs and sNaN invalid.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 12));
    cpu.csr_mut().vl = 4;
    write_f32_vec(
        &mut cpu,
        2,
        &[1.5, -2.25, f32::NAN, f32::from_bits(0x7F80_0001)],
    );
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 1.5f64.to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-2.25f64).to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 2, 8), fp_math::CANONICAL_F64);
    assert_eq!(cpu.vreg_read_elem(11, 3, 8), fp_math::CANONICAL_F64);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);

    // vfwcvt.f.x.v: i32 -> f64.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 11));
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 4, (-3i64) as u64);
    cpu.vreg_write_elem(2, 1, 4, 7);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), (-3.0f64).to_bits());
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), 7.0f64.to_bits());

    // vfwcvt.x.f.v: f32 -> i64 with RNE, and the .rtz variant.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 9));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[2.5, -2.5]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-2i64) as u64);

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 15));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[2.9, -2.9]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), (-2i64) as u64);

    // vfncvt.f.f.v honors the dynamic rounding mode; .rod ignores it.
    let inexact = 0x3FF0_0000_3000_0000u64; // 1 + 3*2^-24
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 20));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, inexact);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F80_0002);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 20));
    cpu.csr_mut().vl = 1;
    cpu.csr_mut().fcsr = 1 << 5; // frm = RTZ
    cpu.vreg_write_elem(2, 0, 8, inexact);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F80_0001);

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 21));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, inexact);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F80_0001);

    // vfncvt.x.f.v: f64 -> i32; vfncvt.f.x.v: i64 -> f32.
    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 17));
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 8, 2.5f64.to_bits());
    cpu.vreg_write_elem(2, 1, 8, (-2.5f64).to_bits());
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from((-2i32) as u32));

    let mut cpu = fp32_cpu(vector_alu_word(0x12, 1, 1, 2, 19));
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 16_777_217);
    cpu.exec(1).unwrap();
    assert_eq!(
        cpu.vreg_read_elem(11, 0, 4),
        u64::from(16_777_216.0f32.to_bits())
    );
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NX, fp_math::FFLAG_NX);
}

#[test]
fn test_vector_fp_widening_arithmetic() {
    // vfwadd.vv: f32 + f32 from vs2/vs1, f64 in vd.
    let mut cpu = fp32_cpu(vector_alu_word(0x30, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![4.0, 6.0]);

    // vfwadd.vf: the scalar is a widened f32.
    let mut cpu = fp32_cpu(vector_alu_word(0x30, 5, 1, 2, 1));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0]);
    cpu.set_fp32(1, 0.5);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![1.5, 2.5]);

    // vfwadd.wv: vs2 is already f64, vs1 is widened.
    let mut cpu = fp32_cpu(vector_alu_word(0x34, 1, 1, 2, 5));
    cpu.csr_mut().vl = 2;
    write_f64_vec(&mut cpu, 2, &[1.5, 2.5]);
    write_f32_vec(&mut cpu, 5, &[0.25, 0.5]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![1.75, 3.0]);

    // vfwsub.vv and vfwmul.vv.
    let mut cpu = fp32_cpu(vector_alu_word(0x32, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![-2.0, -2.0]);

    let mut cpu = fp32_cpu(vector_alu_word(0x38, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f32_vec(&mut cpu, 2, &[1.5, -2.0]);
    write_f32_vec(&mut cpu, 3, &[2.0, 4.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![3.0, -8.0]);

    // vfwmacc.vv: vd = vs1*vs2 + vd, with the product exact in f64.
    let mut cpu = fp32_cpu(vector_alu_word(0x3C, 1, 1, 2, 3));
    cpu.csr_mut().vl = 2;
    write_f64_vec(&mut cpu, 11, &[5.0, -1.0]);
    write_f32_vec(&mut cpu, 2, &[2.0, 2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0, 3.0]);
    cpu.exec(1).unwrap();
    assert_eq!(read_f64_vec(&cpu, 11, 2), vec![11.0, 5.0]);

    // vfwmsac.vv / vfwnmsac.vv sign forms.
    let mut cpu = fp32_cpu(vector_alu_word(0x3E, 1, 1, 2, 3));
    cpu.csr_mut().vl = 1;
    write_f64_vec(&mut cpu, 11, &[5.0]);
    write_f32_vec(&mut cpu, 2, &[2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 1.0f64.to_bits());

    let mut cpu = fp32_cpu(vector_alu_word(0x3F, 1, 1, 2, 3));
    cpu.csr_mut().vl = 1;
    write_f64_vec(&mut cpu, 11, &[5.0]);
    write_f32_vec(&mut cpu, 2, &[2.0]);
    write_f32_vec(&mut cpu, 3, &[3.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), (-1.0f64).to_bits());

    // vfwredusum: acc is vs1[0] at 64 bits, lanes widened from f32.
    let mut cpu = fp32_cpu(vector_alu_word(0x31, 1, 1, 2, 3));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
    cpu.vreg_write_elem(3, 0, 8, 10.0f64.to_bits());
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 20.0f64.to_bits());
}

#[test]
fn test_vector_fp_reciprocal_estimates() {
    // vfrec7.v with 1.0, 2.0, -2.0 and +0.
    let mut cpu = fp32_cpu(vector_alu_word(0x13, 1, 1, 2, 4));
    write_f32_vec(&mut cpu, 2, &[1.0, 2.0, -2.0, 0.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F7F_0000);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0x3EFF_0000);
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 0xBEFF_0000);
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), 0x7F80_0000);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_DZ, fp_math::FFLAG_DZ);

    // vfrsqrt7.v with 1.0, 4.0, -1.0 and +0.
    let mut cpu = fp32_cpu(vector_alu_word(0x13, 1, 1, 2, 5));
    write_f32_vec(&mut cpu, 2, &[1.0, 4.0, -1.0, 0.0]);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3F7F_0000);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0x3EFF_0000);
    assert_eq!(
        cpu.vreg_read_elem(11, 2, 4),
        u64::from(fp_math::CANONICAL_F32)
    );
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), 0x7F80_0000);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_NV, fp_math::FFLAG_NV);
    assert_eq!(cpu.csr().fcsr & fp_math::FFLAG_DZ, fp_math::FFLAG_DZ);

    // e64 vfrec7.
    let mut cpu = vector_cpu(&[vector_alu_word(0x13, 1, 1, 2, 4)]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 1.0f64.to_bits());
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0x3FEF_E000_0000_0000);
}

#[test]
fn test_vector_fp_conversion_reserved_forms() {
    // Selectors 4/5 are not conversions and selector 13 is bf16.
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 4)]);
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 5)]);
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 13)]);
    expect_vector_trap(&[vector_alu_word(0x12, 1, 1, 2, 24)]);

    // Widening/narrowing needs SEW=32: e16 and e64 are reserved.
    for vtype in [0x08u64, 0x18] {
        let raw = vector_alu_word(0x12, 1, 1, 2, 12);
        let mut cpu = fp32_cpu(raw);
        cpu.csr_mut().vtype = vtype;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "vtype={vtype}");
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }

    // EMUL must stay <= 8: e32/m8 widening would need EMUL=16.
    let raw = vector_alu_word(0x12, 1, 1, 2, 12);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vtype = 0x13; // e32, m8
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Widening arithmetic is likewise reserved at SEW=64.
    let raw = vector_alu_word(0x30, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // The wide reductions cannot restart from vstart != 0.
    let raw = vector_alu_word(0x31, 1, 1, 2, 3);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

// ── Fixed-point averaging, scaling and narrowing ─────────

#[test]
fn test_vector_fixed_point_averaging() {
    let run = |raw: u32, vxrm: u64, a: [u64; 2], b: [u64; 2]| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.csr_mut().vcsr = vxrm << 1;
        for (i, (left, right)) in a.iter().zip(b.iter()).enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *left);
            cpu.vreg_write_elem(3, i as u64, 1, *right);
        }
        cpu.regs[1] = b[0];
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)]
    };
    // vaaddu.vv: 0xFF + 0 and 0x01 + 0.
    let vaaddu = vector_alu_word(0x08, 2, 1, 2, 3);
    assert_eq!(run(vaaddu, 0, [0xFF, 1], [0, 0]), [0x80, 1]); // RNU
    assert_eq!(run(vaaddu, 1, [0xFF, 1], [0, 0]), [0x80, 0]); // RNE
    assert_eq!(run(vaaddu, 2, [0xFF, 1], [0, 0]), [0x7F, 0]); // RDN
    assert_eq!(run(vaaddu, 3, [0xFF, 1], [0, 0]), [0x7F, 1]); // ROD
                                                              // .vx form reads the scalar at SEW width.
    assert_eq!(
        run(vector_alu_word(0x08, 6, 1, 2, 1), 0, [0xFF, 0xFF], [0, 0]),
        [0x80, 0x80]
    );

    // vaadd.vv: -1 + 0 and 1 + 0.
    let vaadd = vector_alu_word(0x09, 2, 1, 2, 3);
    assert_eq!(run(vaadd, 0, [0xFF, 1], [0, 0]), [0, 1]);
    assert_eq!(run(vaadd, 1, [0xFF, 1], [0, 0]), [0, 0]);
    assert_eq!(run(vaadd, 2, [0xFF, 1], [0, 0]), [0xFF, 0]);
    assert_eq!(run(vaadd, 3, [0xFF, 1], [0, 0]), [0xFF, 1]);

    // vasubu.vv: 0 - 1 and 1 - 0.
    let vasubu = vector_alu_word(0x0A, 2, 1, 2, 3);
    assert_eq!(run(vasubu, 0, [0, 1], [1, 0]), [0, 1]);
    assert_eq!(run(vasubu, 1, [0, 1], [1, 0]), [0, 0]);
    assert_eq!(run(vasubu, 2, [0, 1], [1, 0]), [0xFF, 0]);
    assert_eq!(run(vasubu, 3, [0, 1], [1, 0]), [0xFF, 1]);

    // vasub.vv: -128 - 0 averages to -64 under every mode.
    let vasub = vector_alu_word(0x0B, 2, 1, 2, 3);
    assert_eq!(run(vasub, 0, [0x80, 1], [0, 0]), [0xC0, 1]);
    assert_eq!(run(vasub, 1, [0x80, 1], [0, 0]), [0xC0, 0]);
    assert_eq!(run(vasub, 2, [0x80, 1], [0, 0]), [0xC0, 0]);
    assert_eq!(run(vasub, 3, [0x80, 1], [0, 0]), [0xC0, 1]);
}

#[test]
fn test_vector_fixed_point_scaling_shifts() {
    let run = |raw: u32, vxrm: u64, values: [u64; 2], scalar_shift: u64| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.csr_mut().vcsr = vxrm << 1;
        for (i, value) in values.iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
            cpu.vreg_write_elem(3, i as u64, 1, scalar_shift);
        }
        cpu.regs[1] = scalar_shift;
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)]
    };
    let vssrl_vx = vector_alu_word(0x2A, 4, 1, 2, 1);
    assert_eq!(run(vssrl_vx, 0, [3, 0xFB], 1), [2, 126]); // RNU
    assert_eq!(run(vssrl_vx, 1, [3, 0xFB], 1), [2, 126]); // RNE
    assert_eq!(run(vssrl_vx, 2, [3, 0xFB], 1), [1, 125]); // RDN
    assert_eq!(run(vssrl_vx, 3, [3, 0xFB], 1), [1, 125]); // ROD
                                                          // The shift is masked to log2(SEW): 9 acts as 1.
    assert_eq!(run(vssrl_vx, 0, [3, 0xFB], 9), [2, 126]);

    let vssra_vx = vector_alu_word(0x2B, 4, 1, 2, 1);
    assert_eq!(run(vssra_vx, 0, [3, 0xFB], 1), [2, 0xFE]); // RNU
    assert_eq!(run(vssra_vx, 1, [3, 0xFB], 1), [2, 0xFE]); // RNE
    assert_eq!(run(vssra_vx, 2, [3, 0xFB], 1), [1, 0xFD]); // RDN
    assert_eq!(run(vssra_vx, 3, [3, 0xFB], 1), [1, 0xFD]); // ROD

    // vv reads the shift from vs1; vi uses the zero-extended 5-bit field.
    let vssrl_vv = vector_alu_word(0x2A, 0, 1, 2, 3);
    assert_eq!(run(vssrl_vv, 0, [3, 0xFB], 1), [2, 126]);
    let vssrl_vi = vector_alu_word(0x2A, 3, 1, 2, 31);
    assert_eq!(run(vssrl_vi, 0, [0xFF, 0xFF], 0), [2, 2]); // shift 31 & 7
    assert_eq!(run(vssrl_vi, 2, [0xFF, 0xFF], 0), [1, 1]);
}

#[test]
fn test_vector_narrowing_shifts() {
    let run = |raw: u32, values: [u64; 2]| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8 destination
        cpu.csr_mut().vl = 2;
        for (i, value) in values.iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 2, *value);
        }
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)]
    };
    // vnsrl/vnsra.vi shift 15: the logical/arithmetic difference only
    // shows once the shift exceeds the destination width.
    let vnsrl_vi = vector_alu_word(0x2C, 3, 1, 2, 15);
    assert_eq!(run(vnsrl_vi, [0x8000, 0x1234]), [1, 0]);
    let vnsra_vi = vector_alu_word(0x2D, 3, 1, 2, 15);
    assert_eq!(run(vnsra_vi, [0x8000, 0x1234]), [0xFF, 0]);

    // .vv and .vx shift sources.
    let mut cpu = vector_cpu(&[vector_alu_word(0x2C, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 2, 0x8000);
    cpu.vreg_write_elem(2, 1, 2, 0x1234);
    cpu.vreg_write_elem(3, 0, 1, 15);
    cpu.vreg_write_elem(3, 1, 1, 15);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 1);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0);

    let mut cpu = vector_cpu(&[vector_alu_word(0x2D, 4, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 15;
    cpu.vreg_write_elem(2, 0, 2, 0x8000);
    cpu.vreg_write_elem(2, 1, 2, 0x1234);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xFF);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0);

    // vncvt.x.x.w is vnsrl.wx with vs1=0 (shift 0) at SEW=32.
    let mut cpu = vector_cpu(&[vector_alu_word(0x2C, 4, 1, 2, 0)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 8, 0xFFFF_FFFF_0000_0007);
    cpu.vreg_write_elem(2, 1, 8, 0x0000_0001_0000_0002);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 7);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 2);
}

#[test]
fn test_vector_narrowing_clip() {
    let run = |raw: u32, vxrm: u64, values: [u64; 2]| -> ([u64; 2], bool) {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8 destination
        cpu.csr_mut().vl = 2;
        cpu.csr_mut().vcsr = vxrm << 1;
        for (i, value) in values.iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 2, *value);
        }
        cpu.exec(1).unwrap();
        (
            [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)],
            cpu.csr().vcsr & 1 != 0,
        )
    };
    // vnclip.vi shift 0 saturates both directions and sets VXSAT.
    let vnclip_vi0 = vector_alu_word(0x2F, 3, 1, 2, 0);
    let (result, sat) = run(vnclip_vi0, 0, [0x1234, 0xEDCC]);
    assert_eq!(result, [0x7F, 0x80]);
    assert!(sat);
    let (result, sat) = run(vnclip_vi0, 0, [0x0010, 0x00F0]);
    assert_eq!(result, [0x10, 0x7F]);
    assert!(sat);

    // vnclip.vi shift 1: 255 rounds to 128 under RNU/RNE and saturates;
    // RDN/ROD stay at 127 without setting VXSAT.
    let vnclip_vi1 = vector_alu_word(0x2F, 3, 1, 2, 1);
    for (vxrm, expect, expect_sat) in [
        (0, [0x7F, 0x01], true),
        (1, [0x7F, 0x00], true),
        (2, [0x7F, 0x00], false),
        (3, [0x7F, 0x01], false),
    ] {
        let (result, sat) = run(vnclip_vi1, vxrm, [0x00FF, 0x0001]);
        assert_eq!(result, expect, "vxrm={vxrm}");
        assert_eq!(sat, expect_sat, "vxrm={vxrm}");
    }

    // vnclipu.vi shift 1: 511 rounds to 256 under RNU and saturates.
    let vnclipu_vi1 = vector_alu_word(0x2E, 3, 1, 2, 1);
    for (vxrm, want) in [(0, [0xFF, 0x01]), (2, [0xFF, 0x01])] {
        let (result, _) = run(vnclipu_vi1, vxrm, [0x01FF, 0x0002]);
        assert_eq!(result, want, "vxrm={vxrm}");
    }
    let (_, sat) = run(vnclipu_vi1, 0, [0x01FF, 0x0002]);
    assert!(sat);
    let (_, sat) = run(vnclipu_vi1, 2, [0x01FF, 0x0002]);
    assert!(!sat);
    let (result, sat) = run(vnclipu_vi1, 0, [0x1234, 0x0000]);
    assert_eq!(result, [0xFF, 0]);
    assert!(sat);
}

#[test]
fn test_vector_narrowing_reserved_forms() {
    // SEW=64 would read 128-bit sources; ELEN=64 forbids it.
    let raw = vector_alu_word(0x2C, 3, 1, 2, 0);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e32/m8 would need EMUL=16 for the narrow source group.
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x13; // e32, m8
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

// ── Widening mixed multiply, high multiply and slide-one ──

#[test]
fn test_vector_vwmulsu() {
    // vwmulsu.vv: signed vs2 x unsigned vs1, widened to 2*SEW.
    let mut cpu = vector_cpu(&[vector_alu_word(0x3A, 2, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 1, 0xFF); // -1
    cpu.vreg_write_elem(2, 1, 1, 0x80); // -128
    cpu.vreg_write_elem(3, 0, 1, 0xFF); // 255
    cpu.vreg_write_elem(3, 1, 1, 0x02);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 0xFF01); // -255
    assert_eq!(cpu.vreg_read_elem(11, 1, 2), 0xFF00); // -256

    // .vx: the scalar is unsigned at SEW width.
    let mut cpu = vector_cpu(&[vector_alu_word(0x3A, 6, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0xFF;
    cpu.vreg_write_elem(2, 0, 1, 0xFF);
    cpu.vreg_write_elem(2, 1, 1, 0x80);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 0xFF01);
    assert_eq!(cpu.vreg_read_elem(11, 1, 2), 0x8080); // -32640
}

#[test]
fn test_vector_high_multiply() {
    let run = |raw: u32| -> [u64; 3] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 3;
        for (i, value) in [0xFFu64, 0x80, 0x12].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
        }
        for (i, value) in [0xFFu64, 0x80, 0x34].iter().enumerate() {
            cpu.vreg_write_elem(3, i as u64, 1, *value);
        }
        cpu.exec(1).unwrap();
        [0, 1, 2].map(|i| cpu.vreg_read_elem(11, i, 1))
    };
    assert_eq!(run(vector_alu_word(0x24, 2, 1, 2, 3)), [0xFE, 0x40, 0x03]); // vmulhu
    assert_eq!(run(vector_alu_word(0x27, 2, 1, 2, 3)), [0x00, 0x40, 0x03]); // vmulh
    assert_eq!(run(vector_alu_word(0x26, 2, 1, 2, 3)), [0xFF, 0xC0, 0x03]); // vmulhsu

    // .vx forms with rs1 = 0xFF.
    let run_vx = |raw: u32| -> [u64; 3] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0;
        cpu.csr_mut().vl = 3;
        cpu.regs[1] = 0xFF;
        for (i, value) in [0xFFu64, 0x80, 0x12].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
        }
        cpu.exec(1).unwrap();
        [0, 1, 2].map(|i| cpu.vreg_read_elem(11, i, 1))
    };
    assert_eq!(
        run_vx(vector_alu_word(0x24, 6, 1, 2, 1)),
        [0xFE, 0x7F, 0x11]
    );
    assert_eq!(
        run_vx(vector_alu_word(0x27, 6, 1, 2, 1)),
        [0x00, 0x00, 0xFF]
    );
    assert_eq!(
        run_vx(vector_alu_word(0x26, 6, 1, 2, 1)),
        [0xFF, 0x80, 0x11]
    );

    // SEW=64 uses a 128-bit intermediate product.
    let run64 = |raw: u32, a: u64, b: u64| -> u64 {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0x18; // e64, m1
        cpu.csr_mut().vl = 1;
        cpu.vreg_write_elem(2, 0, 8, a);
        cpu.vreg_write_elem(3, 0, 8, b);
        cpu.exec(1).unwrap();
        cpu.vreg_read_elem(11, 0, 8)
    };
    assert_eq!(
        run64(
            vector_alu_word(0x27, 2, 1, 2, 3),
            i64::MIN as u64,
            i64::MIN as u64
        ),
        1u64 << 62
    );
    assert_eq!(
        run64(vector_alu_word(0x24, 2, 1, 2, 3), u64::MAX, u64::MAX),
        u64::MAX - 1
    );
    assert_eq!(
        run64(vector_alu_word(0x26, 2, 1, 2, 3), u64::MAX, 2),
        u64::MAX
    );
}

#[test]
fn test_vector_integer_slide_one() {
    let run = |raw: u32| -> [u64; 4] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 4;
        cpu.regs[1] = 9;
        for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
        }
        cpu.exec(1).unwrap();
        [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i, 1))
    };
    assert_eq!(
        run(vector_alu_word(0x0E, 6, 1, 2, 1)),
        [9, 1, 2, 3] // vslide1up.vx
    );
    assert_eq!(
        run(vector_alu_word(0x0F, 6, 1, 2, 1)),
        [2, 3, 4, 9] // vslide1down.vx
    );

    // The scalar is truncated to SEW (0x1FF -> 0xFF for e8), and e32
    // uses the low 32 bits.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 6, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x1FF;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xFF);

    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 6, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x1_0000_0007;
    cpu.vreg_write_elem(2, 0, 4, 10);
    cpu.vreg_write_elem(2, 1, 4, 20);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 7);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 10);
}

// ── Vector memory group addressing (K4.4 tail) ───────────

#[test]
fn test_vector_whole_register_alignment_and_vstart() {
    // vl2re32.v v8, (x1): nf=1 -> two 16-byte registers.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 6, 0, 1, 0x08, 1, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e32
    cpu.regs[1] = 0x8000_0200;
    for i in 0..32u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 0xA0 + i);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_byte(8, 0), 0xA0);
    assert_eq!(cpu.vreg_read_byte(9, 15), 0xBF);

    // vstart counts EEW elements, not bytes: skip the first 4 bytes.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 6, 0, 1, 0x08, 1, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vstart = 1;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..32u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 0xA0 + i);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_byte(8, 0), 0);
    assert_eq!(cpu.vreg_read_byte(8, 4), 0xA4);

    // An unaligned vd for a two-register group traps.
    let raw = vector_mem_word_vd(0x07, 6, 0, 1, 0x08, 1, 1, 9);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // vd=24 with NREG=8 ends exactly at v31.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 0, 1, 0x08, 7, 1, 24)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.phys_write(0x8000_0200, 1, 0x5A);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_byte(24, 0), 0x5A);
}

#[test]
fn test_vector_mixed_width_load_store() {
    // e8 vtype + vle32.v v4: data EMUL=4, vd must be 4-aligned.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 6, 0, 1, 0, 0, 1, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..4u64 {
        cpu.phys_write(0x8000_0200 + i * 4, 4, 0x1122_3300 + i);
    }
    cpu.exec(1).unwrap();
    for i in 0..4u64 {
        assert_eq!(cpu.vreg_read_elem(4, i, 4), 0x1122_3300 + i);
    }

    // vd=5 is unaligned for EMUL=4.
    let raw = vector_mem_word_vd(0x07, 6, 0, 1, 0, 0, 1, 5);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e8/m1 + vlseg2e32.v v8: EMUL=4, fields at v8 and v12.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 6, 0, 1, 0, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..2u64 {
        for f in 0..2u64 {
            cpu.phys_write(0x8000_0200 + i * 8 + f * 4, 4, 0x100 + i * 2 + f);
        }
    }
    cpu.exec(1).unwrap();
    for i in 0..2u64 {
        assert_eq!(cpu.vreg_read_elem(8, i, 4), 0x100 + i * 2);
        assert_eq!(cpu.vreg_read_elem(12, i, 4), 0x101 + i * 2);
    }

    // e8/m2 + vlseg2e32: EMUL=8, fields=2 -> span 16 > 8.
    let raw = vector_mem_word_vd(0x07, 6, 0, 1, 0, 1, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e8/m8 + vle64: EMUL=64 exceeds the 8-register cap.
    let raw = vector_mem_word_vd(0x07, 7, 0, 1, 0, 0, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x03; // e8, m8
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e64/mf2 + vle8: EMUL=1/16 is below the architectural minimum.
    let raw = vector_mem_word_vd(0x07, 0, 0, 1, 0, 0, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x1F; // e64, mf2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_fractional_lmul_segment_fields() {
    // e32/mf2 + vlseg2e8: EMUL=1/8 but each field still occupies one
    // whole register (vd and vd+1), not the same register.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 0, 0, 1, 0, 1, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x17; // e32, mf2
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    for (i, value) in [0x11u64, 0x21, 0x12, 0x22].iter().enumerate() {
        cpu.phys_write(0x8000_0200 + i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x11);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x12);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 0x21);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0x22);
}

#[test]
fn test_vector_indexed_width_and_emul() {
    // e16 data with 8-bit indices.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 1, 3, 0, 1, 11)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..4u64 {
        cpu.vreg_write_elem(3, i, 1, i * 2);
        cpu.phys_write(0x8000_0200 + i * 2, 2, 0x5000 + i);
    }
    cpu.exec(1).unwrap();
    for i in 0..4u64 {
        assert_eq!(cpu.vreg_read_elem(11, i, 2), 0x5000 + i);
    }

    // e8 data with 32-bit indices: index EMUL=4, vs2 must be aligned.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 6, 1, 1, 4, 0, 1, 11)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..4u64 {
        cpu.vreg_write_elem(4, i, 4, i);
        cpu.phys_write(0x8000_0200 + i, 1, 0x60 + i);
    }
    cpu.exec(1).unwrap();
    for i in 0..4u64 {
        assert_eq!(cpu.vreg_read_elem(11, i, 1), 0x60 + i);
    }

    // e64 data with 32-bit indices.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 6, 1, 1, 4, 0, 1, 11)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 4, 0);
    cpu.vreg_write_elem(4, 1, 4, 8);
    cpu.phys_write(0x8000_0200, 8, 0x1122_3344_5566_7788);
    cpu.phys_write(0x8000_0208, 8, 0x99AA_BBCC_DDEE_FF00);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0x1122_3344_5566_7788);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), 0x99AA_BBCC_DDEE_FF00);

    // Index EMUL > 8: e8/m2 + vluxei64.
    let raw = vector_mem_word_vd(0x07, 7, 1, 1, 4, 0, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Index EMUL < 1/8: e64/mf2 + vluxei8.
    let raw = vector_mem_word_vd(0x07, 0, 1, 1, 8, 0, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x1F; // e64, mf2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned index group: e8/m1 + vluxei32 requires vs2 % 4 == 0.
    let raw = vector_mem_word_vd(0x07, 6, 1, 1, 3, 0, 1, 11);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned data group: e8/m2 + vluxei8 with vd=9.
    let raw = vector_mem_word_vd(0x07, 0, 1, 1, 4, 0, 1, 9);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Single-field overlap when the index EEW is narrower than SEW.
    let raw = vector_mem_word_vd(0x07, 0, 1, 1, 11, 0, 1, 11);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_indexed_segments() {
    // vluxseg2ei8.v v8, (x1), v3: 8-bit indices, two 8-bit data fields.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 1, 3, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    for (addr, value) in [(0u64, 0x11u64), (1, 0x21), (4, 0x12), (5, 0x22)] {
        cpu.phys_write(0x8000_0200 + addr, 1, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x11);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x12);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 0x21);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0x22);

    // vsuxseg2ei8.v v8, (x1), v3.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x27, 0, 1, 1, 3, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    cpu.vreg_write_elem(8, 0, 1, 0x33);
    cpu.vreg_write_elem(8, 1, 1, 0x44);
    cpu.vreg_write_elem(9, 0, 1, 0x55);
    cpu.vreg_write_elem(9, 1, 1, 0x66);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.phys_read(0x8000_0200, 1), 0x33);
    assert_eq!(cpu.phys_read(0x8000_0201, 1), 0x55);
    assert_eq!(cpu.phys_read(0x8000_0204, 1), 0x44);
    assert_eq!(cpu.phys_read(0x8000_0205, 1), 0x66);

    // e16 data with 8-bit indices: data width comes from vtype SEW.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 1, 3, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    for (addr, value) in [(0u64, 0x1111u64), (2, 0x2222), (4, 0x3333), (6, 0x4444)] {
        cpu.phys_write(0x8000_0200 + addr, 2, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 2), 0x1111);
    assert_eq!(cpu.vreg_read_elem(8, 1, 2), 0x3333);
    assert_eq!(cpu.vreg_read_elem(9, 0, 2), 0x2222);
    assert_eq!(cpu.vreg_read_elem(9, 1, 2), 0x4444);

    // e8/m2: field step is LMUL, so fields live at v8 and v10.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 1, 4, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 1, 0);
    cpu.vreg_write_elem(4, 1, 1, 4);
    for (addr, value) in [(0u64, 0x11u64), (1, 0x21), (4, 0x12), (5, 0x22)] {
        cpu.phys_write(0x8000_0200 + addr, 1, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x11);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x12);
    assert_eq!(cpu.vreg_read_elem(10, 0, 1), 0x21);
    assert_eq!(cpu.vreg_read_elem(10, 1, 1), 0x22);

    // e32/mf2: fractional data group but one whole register per field.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 1, 4, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x17; // e32, mf2
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 1, 0);
    cpu.vreg_write_elem(4, 1, 1, 8);
    for (addr, value) in [(0u64, 0xA0u64), (4, 0xA1), (8, 0xA2), (12, 0xA3)] {
        cpu.phys_write(0x8000_0200 + addr, 4, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 4), 0xA0);
    assert_eq!(cpu.vreg_read_elem(8, 1, 4), 0xA2);
    assert_eq!(cpu.vreg_read_elem(9, 0, 4), 0xA1);
    assert_eq!(cpu.vreg_read_elem(9, 1, 4), 0xA3);

    // Masked load: only lane 0 is active.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 0, 3, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    cpu.phys_write(0x8000_0200, 1, 0x77);
    cpu.phys_write(0x8000_0201, 1, 0x78);
    cpu.vreg_write_elem(8, 0, 1, 0xEE);
    cpu.vreg_write_elem(8, 1, 1, 0xEE);
    cpu.vreg_write_elem(9, 0, 1, 0xEE);
    cpu.vreg_write_elem(9, 1, 1, 0xEE);
    cpu.vmask_set(0, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x77);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 0x78);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0xEE);

    // vstart restarts at element 1.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 1, 1, 3, 1, 1, 8)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.csr_mut().vstart = 1;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    cpu.phys_write(0x8000_0200, 1, 0x91);
    cpu.phys_write(0x8000_0204, 1, 0x92);
    cpu.phys_write(0x8000_0205, 1, 0x93);
    cpu.vreg_write_elem(8, 0, 1, 0xEE);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x92);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0x93);
}

#[test]
fn test_vector_indexed_segment_checks() {
    // Multi-field load with destination/index overlap: vd=vs2=v8, m2.
    let raw = vector_mem_word_vd(0x07, 0, 1, 1, 8, 1, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e8/m4 with three fields needs 12 registers, over the cap of 8.
    let raw = vector_mem_word_vd(0x07, 0, 1, 1, 4, 2, 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x02; // e8, m4
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // A masked indexed store may use v0 as its data source.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(0x27, 0, 1, 0, 4, 1, 1, 0)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 1;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 1, 0);
    cpu.vreg_write_elem(0, 0, 1, 0x01); // mask bit 0 set and field 0 data
    cpu.vreg_write_elem(1, 0, 1, 0x22);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.phys_read(0x8000_0200, 1), 0x01);
    assert_eq!(cpu.phys_read(0x8000_0201, 1), 0x22);
}

#[test]
fn test_vector_masked_gather() {
    let setup = |raw: u32| -> RiscvCpu {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 4;
        for (i, value) in [10u64, 20, 30, 40].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
            cpu.vreg_write_elem(11, i as u64, 1, 0xEE);
        }
        for (i, value) in [3u64, 0, 1, 2].iter().enumerate() {
            cpu.vreg_write_elem(3, i as u64, 1, *value);
        }
        cpu.vmask_set(0, 0);
        cpu.vmask_set(0, 2);
        cpu
    };
    // vrgather.vv: active lanes 0 and 2 are permuted, others untouched.
    let mut cpu = setup(vector_alu_word(0x0C, 0, 0, 2, 3));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 40);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vrgather.vx with scalar index 2.
    let mut cpu = setup(vector_alu_word(0x0C, 4, 0, 2, 1));
    cpu.regs[1] = 2;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 30);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 30);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vrgather.vi with immediate index 1.
    let mut cpu = setup(vector_alu_word(0x0C, 3, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
}

#[test]
fn test_vector_vrgatherei16() {
    // e8/m1: index EMUL=2, so vs1 must be even.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [10u64, 20, 30, 40].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    for (i, value) in [3u16, 1, 16, 0].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 2, u64::from(*value));
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 40);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0); // index >= VLMAX
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 10);

    // e32/m1: index EMUL=1/2; the 16-bit indices are packed in v3.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [0x1111_1111u64, 0x2222_2222, 0x3333_3333, 0x4444_4444]
        .iter()
        .enumerate()
    {
        cpu.vreg_write_elem(2, i as u64, 4, *value);
    }
    for (i, value) in [2u16, 0, 4, 1].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 2, u64::from(*value));
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3333_3333);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0x1111_1111);
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), 0x2222_2222);

    // e64/m1: index EMUL=1/4; VLMAX=2.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 8, 0xAAAA_AAAA_AAAA_AAAA);
    cpu.vreg_write_elem(2, 1, 8, 0xBBBB_BBBB_BBBB_BBBB);
    cpu.vreg_write_elem(3, 0, 2, 1);
    cpu.vreg_write_elem(3, 1, 2, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0xBBBB_BBBB_BBBB_BBBB);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), 0xAAAA_AAAA_AAAA_AAAA);

    // e8/m2: data group EMUL=2, index EMUL=4; vd must be even and the
    // index group must be 4-aligned.
    let mut cpu = vector_cpu(&[vector_alu_word_rd(0x0E, 0, 0, 12, 2, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 4;
    for (i, value) in [50u64, 60, 70, 80].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
        cpu.vreg_write_elem(12, i as u64, 1, 0xEE);
    }
    for (i, value) in [1u16, 2, 3, 0].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 2, u64::from(*value));
    }
    cpu.vmask_set(0, 1);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(12, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(12, 1, 1), 70);
    assert_eq!(cpu.vreg_read_elem(12, 2, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(12, 3, 1), 0xEE);

    // e64/mf2: index EMUL=1/8 is the fractional minimum and remains legal.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x1F; // e64, mf2
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 0x1234_5678_9ABC_DEF0);
    cpu.vreg_write_elem(3, 0, 2, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0x1234_5678_9ABC_DEF0);
}

#[test]
fn test_vector_vrgatherei16_checks() {
    // Index EMUL > 8: e8/m8 gives 16.
    let raw = vector_alu_word_rd(0x0E, 0, 1, 8, 2, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x03; // e8, m8
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned index group: e8/m1 index EMUL=2 with vs1=3.
    let raw = vector_alu_word(0x0E, 0, 1, 2, 3);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned destination: e8/m2 with vd=11.
    let raw = vector_alu_word_rd(0x0E, 0, 1, 11, 2, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // rd == vs2.
    let raw = vector_alu_word(0x0E, 0, 1, 11, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Destination/index group overlap: vd=v11, index group v10-v11.
    let raw = vector_alu_word(0x0E, 0, 1, 2, 10);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Masked form may not write v0.
    let raw = vector_alu_word_rd(0x0E, 0, 0, 0, 2, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_masked_slides() {
    let setup = |raw: u32| -> RiscvCpu {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 4;
        for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
            cpu.vreg_write_elem(11, i as u64, 1, 0xEE);
        }
        cpu.vmask_set(0, 0);
        cpu.vmask_set(0, 2);
        cpu
    };
    // vslide1up.vx: lane 0 gets the scalar, lane 2 shifts in vs2[1].
    let mut cpu = setup(vector_alu_word(0x0E, 6, 0, 2, 1));
    cpu.regs[1] = 9;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 9);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vslide1down.vx: lane 0 = vs2[1], lane 2 = vs2[3].
    let mut cpu = setup(vector_alu_word(0x0F, 6, 0, 2, 1));
    cpu.regs[1] = 9;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // The slide1down scalar only lands on an active last lane.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 6, 0, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
        cpu.vreg_write_elem(11, i as u64, 1, 0xEE);
    }
    cpu.regs[1] = 9;
    cpu.vmask_set(0, 3);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 9);

    // vslideup.vi offset 1: active lane 0 is below the offset and kept,
    // active lane 2 shifts in vs2[1].
    let mut cpu = setup(vector_alu_word(0x0E, 3, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vslidedown.vi offset 1.
    let mut cpu = setup(vector_alu_word(0x0F, 3, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // slidedown may alias vd and vs2; slideup may not.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 4, 1, 11, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(11, i as u64, 1, *value);
    }
    cpu.regs[1] = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 3);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0);

    for raw in [
        vector_alu_word(0x0E, 3, 1, 11, 1), // slideup vd == vs2
        vector_alu_word(0x0E, 6, 1, 11, 1), // slide1up vd == vs2
    ] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0;
        cpu.csr_mut().vl = 0;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2);
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }

    // e8/m2 with an odd vd is misaligned for the group.
    let raw = vector_alu_word_rd(0x0E, 3, 1, 11, 2, 1);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_masked_fp_slides() {
    let setup = |raw: u32| -> RiscvCpu {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
        write_f32_vec(&mut cpu, 11, &[9.0; 4]);
        cpu.set_fp32(1, 7.0);
        cpu.vmask_set(0, 0);
        cpu.vmask_set(0, 2);
        cpu
    };
    // vfslide1up.vf: lane 0 gets the scalar, lane 2 shifts in vs2[1].
    let mut cpu = setup(vector_alu_word(0x0E, 5, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(7.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from(9.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), u64::from(2.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), u64::from(9.0f32.to_bits()));

    // vfslide1down.vf.
    let mut cpu = setup(vector_alu_word(0x0F, 5, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(2.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from(9.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), u64::from(4.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), u64::from(9.0f32.to_bits()));

    // vfslide1up requires distinct vd/vs2 groups.
    let raw = vector_alu_word(0x0E, 5, 1, 11, 1);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // A masked FP slide may not write v0.
    let raw = vector_alu_word_rd(0x0E, 5, 0, 0, 2, 1);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e32/m2 with an odd vd is misaligned for the group.
    let raw = vector_alu_word_rd(0x0E, 5, 1, 11, 2, 1);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vtype = 0x11; // e32, m2
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_alu_traps_on_nonzero_vstart() {
    for raw in [
        vector_alu_word(0x00, 0, 1, 2, 3), // vadd.vv
        vector_alu_word(0x0C, 0, 1, 2, 3), // vrgather.vv
        vector_alu_word(0x0E, 0, 1, 2, 4), // vrgatherei16.vv
        vector_alu_word(0x0E, 3, 1, 2, 1), // vslideup.vi
    ] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0;
        cpu.csr_mut().vl = 4;
        cpu.csr_mut().vstart = 1;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "{raw:08x}");
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }

    // The check also covers the FP ALU path.
    let raw = vector_alu_word(0x0E, 5, 1, 2, 1); // vfslide1up.vf
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_vta_vma_policy() {
    // Agnostic (vta/vma=1) permits undisturbed; this model always keeps
    // tail lanes and masked-off lanes unchanged. Pin all four bit
    // combinations with sentinel pre-fills.
    for policy in [0x00u64, 0x40, 0x80, 0xC0] {
        // Masked vadd.vv with vl=8 (< VLMAX=16) and mask 0x55.
        let mut cpu = vector_cpu(&[vector_alu_word(0x00, 0, 0, 2, 3)]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = policy; // e8, m1 plus the ta/ma bits
        cpu.csr_mut().vl = 8;
        for i in 0..16u64 {
            cpu.vreg_write_elem(11, i, 1, 0xEE);
            cpu.vreg_write_elem(2, i, 1, i);
            cpu.vreg_write_elem(3, i, 1, 0x10);
        }
        for bit in [0u64, 2, 4, 6] {
            cpu.vmask_set(0, bit);
        }
        cpu.exec(1).unwrap();
        for i in 0..16u64 {
            let expected = if matches!(i, 0 | 2 | 4 | 6) {
                i + 0x10
            } else {
                0xEE
            };
            assert_eq!(
                cpu.vreg_read_elem(11, i, 1),
                expected,
                "policy={policy:#x} lane={i}"
            );
        }
        assert_eq!(cpu.csr().vtype & 0xC0, policy);

        // Masked vle8.v: only active lanes load.
        let mut cpu = vector_cpu(&[vector_mem_word_vd(0x07, 0, 0, 0, 0, 0, 1, 8)]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = policy;
        cpu.csr_mut().vl = 8;
        cpu.regs[1] = 0x8000_0200;
        for i in 0..8u64 {
            cpu.phys_write(0x8000_0200 + i, 1, 0x30 + i);
        }
        for i in 0..16u64 {
            cpu.vreg_write_elem(8, i, 1, 0xEE);
        }
        for bit in [0u64, 2, 4, 6] {
            cpu.vmask_set(0, bit);
        }
        cpu.exec(1).unwrap();
        for i in 0..16u64 {
            let expected = if matches!(i, 0 | 2 | 4 | 6) {
                0x30 + i
            } else {
                0xEE
            };
            assert_eq!(
                cpu.vreg_read_elem(8, i, 1),
                expected,
                "policy={policy:#x} lane={i}"
            );
        }

        // Masked vslideup.vi offset 1.
        let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 3, 0, 2, 1)]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = policy;
        cpu.csr_mut().vl = 8;
        for i in 0..16u64 {
            cpu.vreg_write_elem(11, i, 1, 0xEE);
            cpu.vreg_write_elem(2, i, 1, i);
        }
        for bit in [0u64, 2, 4, 6] {
            cpu.vmask_set(0, bit);
        }
        cpu.exec(1).unwrap();
        for i in 0..16u64 {
            let expected = match i {
                0 => 0xEE, // active but below the slide offset
                2 => 1,
                4 => 3,
                6 => 5,
                _ => 0xEE,
            };
            assert_eq!(
                cpu.vreg_read_elem(11, i, 1),
                expected,
                "policy={policy:#x} lane={i}"
            );
        }
    }
}

#[test]
fn test_vector_shift_left_and_zimm5() {
    // vsll.vv/vx/vi share funct6 0x25 with vmul.
    let mut cpu = vector_cpu(&[vector_alu_word(0x25, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    for (i, value) in [1u64, 1, 2, 2].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(
        [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i, 1)),
        [2, 4, 12, 16]
    );

    let mut cpu = vector_cpu(&[vector_alu_word(0x25, 4, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    cpu.regs[1] = 3;
    cpu.exec(1).unwrap();
    assert_eq!(
        [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i, 1)),
        [8, 16, 24, 32]
    );

    // Shift-immediate amounts are zimm5 (zero-extended); with SEW=64 a
    // sign-extended 23 would shift by 55. This is the exact word the
    // official rootfs executes.
    let mut cpu = vector_cpu(&[0x968BB457]); // vsll.vi v8, v8, 23
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(8, 0, 8, 1);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 8), 1 << 23);

    let mut cpu = vector_cpu(&[vector_alu_word(0x28, 3, 1, 2, 23)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 1 << 40);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 1 << 17);

    let mut cpu = vector_cpu(&[vector_alu_word(0x29, 3, 1, 2, 23)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 0x8000_0000_0000_0000);
    cpu.exec(1).unwrap();
    let expected = ((0x8000_0000_0000_0000u64 as i64) >> 23) as u64;
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), expected);
}

fn sv39_perm_cpu() -> RiscvCpu {
    let mut cpu = cpu_with_ram("sv39-perm", 0x1_0000, 0);
    // Allow S-mode accesses to the whole address space.
    cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    // Sv39 root @ PPN 1, L1 @ PPN 2, L0 @ PPN 3.
    let mut write = |offset: u64, value: u64| {
        cpu.load_binary(&value.to_le_bytes(), offset)
            .expect("load binary")
    };
    write(0x1000, (2 << 10) | 1);
    write(0x2000, (3 << 10) | 1);
    // VA 0x1000 -> PA 0x4000: U page readable/writable.
    write(0x3008, (4 << 10) | 0x1 | 0x2 | 0x4 | 0x10 | 0x40 | 0x80);
    // VA 0x2000 -> PA 0x5000: supervisor execute-only page.
    write(0x3010, (5 << 10) | 0x1 | 0x8 | 0x40 | 0x80);
    cpu.load_binary(&0x1122_3344u32.to_le_bytes(), 0x4000)
        .expect("load data");
    cpu.load_binary(&0x5566_7788u32.to_le_bytes(), 0x5000)
        .expect("load data");
    cpu.csr_mut().satp = (8u64 << 60) | 1;
    cpu
}

#[test]
fn sv39_tlb_rechecks_sum_on_hit() {
    let mut cpu = sv39_perm_cpu();
    cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | (1 << 11) | csr::MSTATUS_SUM;
    let lw_x6_0_x5: u32 = (5 << 15) | (2 << 12) | (6 << 7) | 0x03;
    cpu.load_binary(&lw_x6_0_x5.to_le_bytes(), 0)
        .expect("load lw");
    cpu.set_reg(5, 0x1000);
    cpu.set_pc(0);
    cpu.exec(1).expect("load under SUM");
    assert_eq!(cpu.reg(6), 0x1122_3344);
    assert_eq!(cpu.csr().mcause, 0);

    // Drop SUM directly so the cached TLB entry must be revalidated on hit.
    cpu.csr_mut().mstatus &= !csr::MSTATUS_SUM;
    cpu.set_pc(0);
    cpu.exec(1).expect("faulting load");
    assert_eq!(cpu.csr().mcause, 13);
    assert_eq!(cpu.csr().mtval, 0x1000);
}

#[test]
fn sv39_tlb_rechecks_mxr_on_hit() {
    let mut cpu = sv39_perm_cpu();
    cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | (1 << 11) | csr::MSTATUS_MXR;
    let lw_x6_0_x5: u32 = (5 << 15) | (2 << 12) | (6 << 7) | 0x03;
    cpu.load_binary(&lw_x6_0_x5.to_le_bytes(), 0)
        .expect("load lw");
    cpu.set_reg(5, 0x2000);
    cpu.set_pc(0);
    cpu.exec(1).expect("load under MXR");
    assert_eq!(cpu.reg(6), 0x5566_7788);
    assert_eq!(cpu.csr().mcause, 0);

    // Clear MXR directly: the cached TLB entry must no longer permit a load.
    cpu.csr_mut().mstatus &= !csr::MSTATUS_MXR;
    cpu.set_pc(0);
    cpu.exec(1).expect("faulting load");
    assert_eq!(cpu.csr().mcause, 13);
    assert_eq!(cpu.csr().mtval, 0x2000);
}

fn encode_elf64(entry: u64, segments: &[(u64, u64, &[u8])]) -> Vec<u8> {
    let phoff = 64usize;
    let phentsize = 56usize;
    let data_off = 0x100usize;
    let total_data: usize = segments.iter().map(|(_, _, data)| data.len()).sum();
    let mut buf = vec![0u8; data_off + total_data];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    buf[18..20].copy_from_slice(&243u16.to_le_bytes()); // EM_RISCV
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[24..32].copy_from_slice(&entry.to_le_bytes());
    buf[32..40].copy_from_slice(&(phoff as u64).to_le_bytes());
    buf[52..54].copy_from_slice(&64u16.to_le_bytes());
    buf[54..56].copy_from_slice(&(phentsize as u16).to_le_bytes());
    buf[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());
    let mut data_cursor = data_off;
    for (index, (vaddr, memsz, data)) in segments.iter().enumerate() {
        let ph = phoff + index * phentsize;
        buf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        buf[ph + 4..ph + 8].copy_from_slice(&6u32.to_le_bytes()); // R/W
        buf[ph + 8..ph + 16].copy_from_slice(&(data_cursor as u64).to_le_bytes());
        buf[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
        buf[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes());
        buf[ph + 32..ph + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
        buf[ph + 40..ph + 48].copy_from_slice(&memsz.to_le_bytes());
        buf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[data_cursor..data_cursor + data.len()].copy_from_slice(data);
        data_cursor += data.len();
    }
    buf
}

#[test]
fn elf_loader_zeroes_bss_and_handles_bss_only_segments() {
    use rhetsim_kit::boot::BootProtocol;

    let mut cpu = cpu_with_ram("elf", 0x4000, 0x8000_0000);
    cpu.load_binary(&[0xAA; 32], 0x1000).expect("prefill");
    cpu.load_binary(&[0xAA; 24], 0x1100).expect("prefill");
    let image = encode_elf64(
        0x8000_1000,
        &[(0x8000_1000, 12, &[1, 2, 3, 4]), (0x8000_1100, 8, &[])],
    );
    let entry = cpu.load_aux_image(&image, 0).expect("load ELF firmware");
    assert_eq!(entry, 0x8000_1000);
    for (offset, expected) in [0u64, 1, 2, 3].iter().zip([1u64, 2, 3, 4]) {
        assert_eq!(cpu.phys_read(0x8000_1000 + offset, 1), expected);
    }
    for offset in 4..12u64 {
        assert_eq!(cpu.phys_read(0x8000_1000 + offset, 1), 0);
    }
    for offset in 0..8u64 {
        assert_eq!(cpu.phys_read(0x8000_1100 + offset, 1), 0);
    }
    assert_eq!(cpu.phys_read(0x8000_100C, 1), 0xAA);
}

#[test]
fn loader_reports_bounds_and_elf_validation_errors() {
    use rhetsim_kit::boot::BootProtocol;

    let mut cpu = cpu_with_ram("bounds", 16, 0);
    assert!(cpu.load_binary(&[0xAA; 4], 14).is_err());
    assert_eq!(cpu.phys_read(14, 1), 0);

    let empty_bus = Arc::new(MemBus::new("empty-bus"));
    let mut bus_cpu = RiscvCpu::with_bus("bus-load", empty_bus, 0);
    assert!(bus_cpu.load_binary(&[1], 0).is_err());

    let bad_sizes = encode_elf64(0, &[(0, 2, &[1, 2, 3, 4])]);
    let mut bad_cpu = cpu_with_ram("bad-elf", 0x1000, 0);
    assert!(bad_cpu.load_aux_image(&bad_sizes, 0).is_err());

    let short_file = {
        let mut image = encode_elf64(0, &[(0, 4, &[1])]);
        // Report a filesz larger than the available file bytes.
        let ph = 64usize;
        image[32 + ph..40 + ph].copy_from_slice(&64u64.to_le_bytes());
        image
    };
    assert!(bad_cpu.load_aux_image(&short_file, 0).is_err());
}
