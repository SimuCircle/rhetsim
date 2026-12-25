//! Scalar ISA, CSR, atomic, trap, privilege, PMP and WFI/idle tests.

use super::*;
use crate::helpers::*;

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

fn sc_i(op: u32, rd: u32, f3: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}

fn sc_s(imm: i32, rs2: u32, rs1: u32, f3: u32) -> u32 {
    let imm = imm as u32;
    ((imm >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | ((imm & 0x1F) << 7) | 0x23
}

fn sc_amo(f5: u32, rd: u32, f3: u32, rs1: u32, rs2: u32) -> u32 {
    (f5 << 27) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | 0x2F
}

fn sc_ram_with(insns: &[u32], extra: &[(u64, u32)]) -> RiscvCpu {
    let mut cpu = cpu_with_ram("sc-amo", 8192, 0);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load code");
    }
    for &(offset, insn) in extra {
        cpu.load_binary(&insn.to_le_bytes(), offset)
            .expect("load extra");
    }
    cpu.set_pc(0);
    cpu
}

#[test]
fn lr_sc_checks_size_value_and_store_invalidation() {
    let ecall = 0x0000_0073;
    let insns = [
        sc_i(0x13, 2, 0, 0, 0x400), // addi x2, x0, 0x400
        sc_i(0x13, 1, 0, 0, 42),    // addi x1, x0, 42
        sc_s(0, 1, 2, 2),           // sw x1, 0(x2)
        sc_amo(0x02, 3, 2, 2, 0),   // lr.w x3, (x2)
        sc_i(0x13, 4, 0, 0, 7),     // addi x4, x0, 7
        sc_s(0, 4, 2, 2),           // sw x4, 0(x2) -> invalidates reservation
        sc_amo(0x03, 5, 2, 2, 4),   // sc.w x5, x4, (x2) -> fail
        sc_amo(0x02, 3, 2, 2, 0),   // lr.w x3, (x2)
        sc_amo(0x03, 6, 3, 2, 1),   // sc.d x6, x1, (x2) -> size mismatch fail
        sc_amo(0x02, 3, 2, 2, 0),   // lr.w x3, (x2)
        sc_i(0x13, 7, 0, 0, 99),    // addi x7, x0, 99
        sc_amo(0x03, 8, 2, 2, 7),   // sc.w x8, x7, (x2) -> succeed
        sc_i(0x03, 9, 2, 2, 0),     // lw x9, 0(x2)
        ecall,
    ];
    let mut cpu = sc_ram_with(&insns, &[]);
    cpu.exec(50).unwrap();
    assert_eq!(cpu.reg(5), 1, "store between LR/SC invalidates");
    assert_eq!(cpu.reg(6), 1, "SC width mismatch fails");
    assert_eq!(cpu.reg(8), 0, "fresh LR/SC succeeds");
    assert_eq!(cpu.reg(9), 99, "successful SC wrote new value");
    assert_eq!(cpu.reg(3), 7, "second LR observed stored value");
}

#[test]
fn sc_fails_if_memory_changed_externally() {
    let ecall = 0x0000_0073;
    let insns = [
        sc_i(0x13, 2, 0, 0, 0x400),
        sc_i(0x13, 1, 0, 0, 42),
        sc_s(0, 1, 2, 2),
        sc_amo(0x02, 3, 2, 2, 0), // lr.w x3, (x2) -> value 42
        sc_i(0x13, 4, 0, 0, 99),
        sc_amo(0x03, 5, 2, 2, 4), // sc.w x5, x4, (x2)
        ecall,
    ];
    let mut cpu = sc_ram_with(&insns, &[]);
    cpu.exec(5).unwrap();
    assert_eq!(cpu.reg(3), 42);
    // Simulate a DMA/device write that bypasses the CPU store path.
    cpu.phys_write(0x400, 4, 77);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.reg(5), 1, "changed value must fail SC");
    assert_eq!(cpu.phys_read(0x400, 4), 77);
}

#[test]
fn trap_invalidates_lr_reservation() {
    // Handler at 0x200 sets a marker and advances mepc by 4 before MRET.
    let handler = [
        sc_i(0x13, 7, 0, 0, 0x55),
        (0x341 << 20) | (2 << 12) | (6 << 7) | 0x73, // csrrs x6, mepc, x0
        sc_i(0x13, 6, 0, 6, 4),
        (0x341 << 20) | (6 << 15) | (1 << 12) | 0x73, // csrrw x0, mepc, x6
        0x3020_0073,                                  // mret
    ];
    let insns = [
        sc_i(0x13, 2, 0, 0, 0x400),
        sc_i(0x13, 1, 0, 0, 42),
        sc_s(0, 1, 2, 2),
        sc_amo(0x02, 3, 2, 2, 0), // lr.w
        0x0000_0073,              // ecall -> trap clears reservation
        sc_amo(0x03, 5, 2, 2, 1), // sc.w must fail
        0x0000_006F,              // jal x0, 0 (self loop)
    ];
    let mut cpu = sc_ram_with(&insns, &[(0x200, 0)]);
    for (i, insn) in handler.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), 0x200 + (i * 4) as u64)
            .unwrap();
    }
    cpu.csr_mut().mtvec = 0x200;
    cpu.exec(200).unwrap();
    assert_eq!(cpu.reg(7), 0x55, "trap handler ran");
    assert_eq!(cpu.reg(5), 1, "trap invalidated LR reservation");
    assert_eq!(cpu.phys_read(0x400, 4), 42);
}

#[test]
fn amo_and_lr_sc_reject_misaligned_addresses() {
    let setup = [sc_i(0x13, 2, 0, 0, 0x402), sc_i(0x13, 1, 0, 0, 1)];
    for (name, insn, cause) in [
        ("lr.w", sc_amo(0x02, 3, 2, 2, 0), 4u64),
        ("sc.w", sc_amo(0x03, 3, 2, 2, 1), 6u64),
        ("amoadd.w", sc_amo(0x00, 3, 2, 2, 1), 6u64),
        ("lr.d", sc_amo(0x02, 3, 3, 2, 0), 4u64),
        ("sc.d", sc_amo(0x03, 3, 3, 2, 1), 6u64),
        ("amoadd.d", sc_amo(0x00, 3, 3, 2, 1), 6u64),
    ] {
        let mut cpu = sc_ram_with(&[setup[0], setup[1], insn], &[]);
        cpu.exec(20).unwrap();
        assert_eq!(cpu.csr().mcause, cause, "{name}");
        assert_eq!(cpu.csr().mtval, 0x402, "{name}");
        assert_eq!(cpu.reg(3), 0, "{name}: rd must not be written");
    }
}

#[test]
fn test_wfi_with_software_interrupt_enabled_parks() {
    use rhetsim_core::backend::mttcg::MttcgPlatform;
    use rhetsim_core::wake::WakeHook;
    use rhetsim_cpu_riscv::RiscvMttcgHart;
    use rhetsim_runtime::mttcg::{
        run_mttcg_boot, MttcgBootSpec, MttcgClock, MttcgConfig, MttcgHart, MttcgMode, MttcgTuning,
    };
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    struct WfiPlatform {
        clock: Arc<AtomicU64>,
    }
    impl MttcgPlatform for WfiPlatform {
        fn num_harts(&self) -> usize {
            1
        }
        fn shared_clock(&self) -> Arc<AtomicU64> {
            Arc::clone(&self.clock)
        }
        fn mtime(&self) -> u64 {
            self.clock.load(Ordering::Acquire)
        }
        fn tick(&self, steps: u64) {
            self.clock.fetch_add(steps, Ordering::AcqRel);
        }
        fn set_wake_hook(&self, _hook: Option<WakeHook>) {}
        fn set_smp_claim(&self, _enabled: bool) {}
        fn take_uart_output(&self) -> Vec<u8> {
            Vec::new()
        }
    }

    let tuning = MttcgTuning {
        timebase_hz: 10_000_000,
        idle_slice_ticks: 100_000,
        idle_batch_jump: 10_000_000,
        idle_horizon_ticks: 36_000_000_000,
        idle_batch_rounds: 10,
        init_marker: Vec::new(),
        early_stop_on_init: false,
    };
    let config = MttcgConfig {
        enabled: true,
        mode: Some(MttcgMode::Safe),
        clock: MttcgClock::Aggregate,
        slice: 1,
    };
    for (mie, expect_parked) in [(csr::MIP_MSIP, true), (csr::MIP_SSIP, true), (0, false)] {
        let platform: Arc<dyn MttcgPlatform> = Arc::new(WfiPlatform {
            clock: Arc::new(AtomicU64::new(0)),
        });
        let mut cpu = cpu_with_ram("wfi", 0x1000, 0);
        for (index, insn) in [0x1050_0073u32, 0x0010_0093, 0x0000_0073]
            .iter()
            .enumerate()
        {
            cpu.load_binary(&insn.to_le_bytes(), (index * 4) as u64)
                .expect("load binary");
        }
        cpu.set_pc(0);
        cpu.csr_mut().mie = mie;
        let hart = RiscvMttcgHart::new(cpu, 0, Arc::clone(&platform));
        let mut console_out = None;
        let mut all_output = Vec::new();
        let (restored, result) = run_mttcg_boot(
            vec![Box::new(hart) as Box<dyn MttcgHart>],
            platform,
            MttcgBootSpec {
                stop: Arc::new(AtomicBool::new(false)),
                max_steps: 10,
                interactive: false,
                config: &config,
                mode: MttcgMode::Safe,
                tuning: &tuning,
                console_out: &mut console_out,
                all_output: &mut all_output,
                poll_io: None,
                device_poll: None,
                device_next_event: None,
                timeline: None,
                fence_epoch: Arc::new(AtomicU64::new(0)),
            },
        );
        let stats = result.expect("mttcg boot");
        let hart = restored
            .into_iter()
            .next()
            .expect("restored hart")
            .into_any()
            .downcast::<RiscvMttcgHart>()
            .expect("RISC-V hart");
        if expect_parked {
            assert!(stats.paused, "mie={mie:#x}");
            assert_eq!(stats.steps, 1, "only WFI should retire for mie={mie:#x}");
            assert!(hart.has_external_wake_source(), "mie={mie:#x}");
            assert!(hart.cpu.is_waiting_for_interrupt(), "mie={mie:#x}");
            assert_eq!(hart.cpu.reg(1), 0, "mi={mie:#x}: must not resume as NOP");
        } else {
            assert!(!stats.paused, "mie={mie:#x}");
            assert!(hart.cpu.is_halted(), "mie={mie:#x}");
            assert_eq!(hart.cpu.reg(1), 1, "mie={mie:#x}");
        }
    }
}

#[test]
fn test_execution_backend_state_roundtrips_complete_arch_state() {
    let mut cpu = cpu_with_ram_type("state-src", 4096, 0x8000_0000, RiscvCpuType::Virt);
    cpu.regs[5] = 0xDEAD_BEEF_CAFE_BABE;
    cpu.fregs[3] = 0x4009_21FB_5444_2D18;
    cpu.vregs[2] = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888];
    cpu.pc = 0x8000_0020;
    cpu.halted = false;
    cpu.priv_mode = csr::PRV_S;
    cpu.insn_size = 2;
    cpu.insn_count = 123;
    cpu.idle_time = 7;
    cpu.reservation = Some(rhetsim_cpu_riscv::isa::arch::Reservation {
        pa: 0x8000_0040,
        size: 8,
        value: 0x1122_3344_5566_7788,
    });
    cpu.wfi = true;
    cpu.wfi_pulse = true;
    cpu.suppress_instret = true;
    cpu.cur_raw = 0x1234;
    let initial_misa = cpu.csr().misa;
    cpu.csr_mut().write(csr::MISA, initial_misa & !(1 << 12));
    cpu.csr_mut().mcounteren = 0x5;
    cpu.csr_mut().scounteren = 0x3;
    cpu.csr_mut().mstatus = csr::MSTATUS_MPIE | csr::MSTATUS_FS_INITIAL;
    cpu.csr_mut().mscratch = 0x55AA;
    cpu.csr_mut().satp = (8 << 60) | 0x12345;
    cpu.csr_mut().fcsr = 0x80;
    cpu.csr_mut().pmpaddr[0] = 0x2000;
    cpu.csr_mut().vstart = 1;
    cpu.csr_mut().vl = 2;
    cpu.csr_mut().vtype = 3;
    cpu.csr_mut().vcsr = 7;

    let state = cpu.save_state().expect("save state");
    let mut restored = cpu_with_ram_type("state-dst", 4096, 0x8000_0000, RiscvCpuType::Virt);
    restored.regs[5] = 0;
    restored.load_state(&state).expect("load state");

    assert_eq!(restored.regs[5], 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(restored.regs[0], 0);
    assert_eq!(restored.fregs[3], 0x4009_21FB_5444_2D18);
    assert_eq!(
        restored.vregs[2],
        [0x1111_2222_3333_4444, 0x5555_6666_7777_8888]
    );
    assert_eq!(restored.pc, 0x8000_0020);
    assert!(!restored.halted);
    assert_eq!(restored.priv_mode, csr::PRV_S);
    assert_eq!(restored.insn_size, 2);
    assert_eq!(restored.insn_count, 123);
    assert_eq!(restored.idle_time, 7);
    assert_eq!(
        restored.reservation,
        Some(rhetsim_cpu_riscv::isa::arch::Reservation {
            pa: 0x8000_0040,
            size: 8,
            value: 0x1122_3344_5566_7788,
        })
    );
    assert!(restored.wfi);
    assert!(restored.wfi_pulse);
    assert!(restored.suppress_instret);
    assert_eq!(restored.cur_raw, 0x1234);
    assert_eq!(
        restored.csr.mstatus,
        csr::MSTATUS_MPIE | csr::MSTATUS_FS_INITIAL
    );
    assert_eq!(restored.csr.mscratch, 0x55AA);
    assert_eq!(restored.csr.satp, (8 << 60) | 0x12345);
    assert_eq!(restored.csr.fcsr, 0x80);
    assert_eq!(restored.csr.misa, initial_misa & !(1 << 12));
    assert!(!restored.csr.has_m());
    assert_eq!(restored.csr.mcounteren, 0x5);
    assert_eq!(restored.csr.scounteren, 0x3);
    assert_eq!(restored.csr.pmpaddr[0], 0x2000);
    assert_eq!(restored.csr.vstart, 1);
    assert_eq!(restored.csr.vl, 2);
    assert_eq!(restored.csr.vtype, 3);
    assert_eq!(restored.csr.vcsr, 7);
}

#[test]
fn test_legacy_state_lengths_are_validated() {
    use rhetsim_core::error::RhetError;
    let mut cpu = cpu_with_ram_type("legacy-state", 4096, 0x8000_0000, RiscvCpuType::Virt);
    let mut legacy = Vec::new();
    for index in 0..32u64 {
        legacy.extend_from_slice(&(index + 1).to_le_bytes());
    }
    legacy.extend_from_slice(&0x8000_0100u64.to_le_bytes());
    legacy.push(1);
    cpu.load_state(&legacy).expect("original 265-byte format");
    assert_eq!(cpu.reg(1), 2);
    assert_eq!(cpu.reg(0), 0);
    assert_eq!(cpu.pc(), 0x8000_0100);
    assert!(cpu.is_halted());

    let mut unsupported = legacy.clone();
    unsupported.push(3);
    unsupported.extend_from_slice(&[0; 10]);
    let error = cpu.load_state(&unsupported).expect_err("short CSR payload");
    assert!(matches!(error, RhetError::SnapshotError(_)), "{error}");
}

fn csr_instr(funct3: u32, rd: u32, rs1: u32, csr_addr: u16) -> u32 {
    (u32::from(csr_addr) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x73
}

#[test]
fn test_sstc_stimecmp_s_mode_access_requires_menvcfg_stce() {
    let write_stimecmp = csr_instr(1, 0, 1, csr::STIMECMP);
    let read_stimecmp = csr_instr(2, 2, 0, csr::STIMECMP);
    let mut cpu = cpu_with(&[addi(1, 0, 100), write_stimecmp, read_stimecmp, 0x00000073]);
    cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    cpu.csr_mut().mtvec = 0x8000_0100;
    cpu.set_priv_mode(csr::PRV_S);

    // STCE defaults to 0: S-mode write to STIMECMP traps as illegal.
    cpu.exec(2).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(write_stimecmp));
    assert_eq!(cpu.csr().mepc, 0x8000_0004);
    assert_eq!(cpu.csr().stimecmp, u64::MAX);
    assert!(!cpu.csr().sstc_active);

    // With STCE set, the access succeeds.
    let mut cpu = cpu_with(&[addi(1, 0, 100), write_stimecmp, read_stimecmp, 0x00000073]);
    cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    cpu.csr_mut().menvcfg = csr::MENVCFG_STCE;
    cpu.set_priv_mode(csr::PRV_S);
    cpu.exec(3).unwrap();
    assert_eq!(cpu.csr().stimecmp, 100);
    assert!(cpu.csr().sstc_active);
    assert_eq!(cpu.reg(2), 100);

    // M-mode access is unaffected by menvcfg.STCE.
    let mut cpu = cpu_with(&[addi(1, 0, 200), write_stimecmp, read_stimecmp, 0x00000073]);
    cpu.exec(3).unwrap();
    assert_eq!(cpu.csr().stimecmp, 200);
    assert!(cpu.csr().sstc_active);
    assert_eq!(cpu.reg(2), 200);
}

#[test]
fn test_menvcfg_csr_write_sets_stce() {
    // x1 = 1 << 63, csrrw x0, menvcfg, x1; csrrs x2, menvcfg, x0
    let set_stce = addi(1, 0, 1);
    let csrrw = csr_instr(1, 0, 1, csr::MENVCFG);
    let csrrs = csr_instr(2, 2, 0, csr::MENVCFG);
    // Shift x1 left by 63 via slli with the immediate 63: use the helper.
    let slli = (63u32 << 20) | (1 << 15) | (1 << 12) | (1 << 7) | 0x13;
    let mut cpu = cpu_with(&[set_stce, slli, csrrw, csrrs, 0x00000073]);
    cpu.exec(4).unwrap();
    assert_eq!(cpu.csr().menvcfg, csr::MENVCFG_STCE);
    assert_eq!(cpu.reg(2), csr::MENVCFG_STCE);
}

#[test]
fn failed_partial_store_still_bumps_mttcg_store_epoch() {
    use rhetsim_cpu_riscv::AtomicMonitor;
    use rhetsim_kit::mem::{MemAttrs, MemTarget};
    use rhetsim_mem_dram::Dram;
    use std::sync::atomic::AtomicU64;

    let dram = Arc::new(Dram::with_base("dram", 4096, 0));
    let mut bus = MemBus::new("partial-store-bus");
    bus.map(dram as Arc<dyn MemTarget>, 0, MemAttrs::rw(), None)
        .expect("map dram");
    let bus = Arc::new(bus);

    let monitor = Arc::new(AtomicMonitor::new());
    // Another hart's LR reservation on the range touched by the first segment.
    monitor.lock().reserve(1, 0xffc, 8, 0x1234);
    let mut cpu = RiscvCpu::with_bus_type("partial-store", bus, 0, RiscvCpuType::default());
    cpu.enable_mttcg(
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        Arc::clone(&monitor),
    );
    let insns = [
        (1u32 << 12) | (2 << 7) | 0x37, // lui x2, 1
        addi(2, 2, -4),                 // x2 = 0xffc
        addi(1, 0, 0x55),               // x1 = 0x55
        sd(1, 2, 0),                    // sd x1, 0(x2): crosses into unmapped 0x1000
    ];
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load code");
    }
    cpu.set_pc(0);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.csr().mcause, 7);
    assert_eq!(cpu.phys_read(0xffc, 4), 0x55, "first segment committed");
    assert_eq!(
        monitor.lock().check_reservation(1, 0xffc, 8),
        None,
        "failed partial store must advance the shared store epoch"
    );
}
