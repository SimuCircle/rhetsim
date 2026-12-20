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
