#[path = "../../../support/cpu.rs"]
mod cpu_support;

use cpu_support::arm_cpu_with_ram;
use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_cpu_arm::cpu::*;

fn cpu_with(insns: &[u32]) -> ArmCpu {
    let mut cpu = arm_cpu_with_ram("test", 65536, 0);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64);
    }
    cpu.set_pc(0);
    cpu
}

#[test]
fn bus_backend_wrapping_addresses_do_not_panic() {
    let mut cpu = arm_cpu_with_ram("wrap", 4096, 0);
    // addr + size wraps past u64::MAX; the old check passed the wrapped
    // value and indexed out of bounds.
    assert_eq!(cpu.mem_read(0xFFFF_FFFF_FFFF_FFFE, 4), 0);
    cpu.mem_write(0xFFFF_FFFF_FFFF_FFFE, 4, 0xDEAD_BEEF);
    // addr + size exactly overflowing the memory window end.
    assert_eq!(cpu.mem_read(0x1000 - 2, 4), 0);
    cpu.mem_write(0x1000 - 2, 4, 0xDEAD_BEEF);
    // In-range access still works.
    cpu.load_binary(&[1, 2, 3, 4], 0);
    assert_eq!(cpu.mem_read(0, 4), 0x0403_0201);
}

#[test]
fn test_movz_add() {
    // MOVZ X0, #10;  MOVZ X1, #20;  ADD X2, X0, X1;  SVC #0
    let mut cpu = cpu_with(&[
        0xD2800140, // MOVZ X0, #10
        0xD2800281, // MOVZ X1, #20
        0x8B010002, // ADD X2, X0, X1
        0xD4000001, // SVC #0
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 30);
    assert!(cpu.is_halted());
}

#[test]
fn test_sub_imm() {
    // MOVZ X0, #100;  SUB X1, X0, #42;  SVC #0
    let mut cpu = cpu_with(&[
        0xD2800C80, // MOVZ X0, #100
        0xD100A801, // SUB X1, X0, #42
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 58);
}

#[test]
fn test_str_ldr() {
    // MOVZ X0, #42;  MOVZ X1, #0x100;  STR X0, [X1];  LDR X2, [X1];  SVC #0
    let mut cpu = cpu_with(&[
        0xD2800540, // MOVZ X0, #42
        0xD2802001, // MOVZ X1, #0x100
        0xF9000020, // STR X0, [X1]
        0xF9400022, // LDR X2, [X1]
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 42);
}

#[test]
fn test_b_cond() {
    // MOVZ X0, #10;  MOVZ X1, #10;  SUBS XZR, X0, X1;  B.EQ +8;  MOVZ X2, #99;  MOVZ X3, #1; SVC #0
    let mut cpu = cpu_with(&[
        0xD2800140, // MOVZ X0, #10
        0xD2800141, // MOVZ X1, #10
        0xEB01001F, // SUBS XZR, X0, X1
        0x54000040, // B.EQ +8 (skip 1 insn, land at MOVZ X3)
        0xD2800C62, // MOVZ X2, #99
        0xD2800023, // MOVZ X3, #1
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 0); // skipped
    assert_eq!(cpu.reg(3), 1); // B.EQ lands here
}

#[test]
fn test_bl_ret() {
    // BL +8;  MOVZ X0, #99;  SVC #0;  <func:> MOVZ X1, #42;  RET
    let mut cpu = cpu_with(&[
        0x94000003, // BL +12 (to insn at offset 12)
        0xD2800C60, // MOVZ X0, #99
        0xD4000001, // SVC #0
        0xD2800541, // MOVZ X1, #42
        0xD65F03C0, // RET
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 42); // func executed
    assert_eq!(cpu.reg(0), 99); // returned to after BL
}

#[test]
fn test_cbz() {
    // MOVZ X0, #0;  CBZ X0, +8;  MOVZ X1, #99;  MOVZ X2, #1;  SVC #0
    let mut cpu = cpu_with(&[
        0xD2800000, // MOVZ X0, #0
        0xB4000040, // CBZ X0, +8 (skip 1 insn, land at MOVZ X2)
        0xD2800C61, // MOVZ X1, #99
        0xD2800022, // MOVZ X2, #1
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 0); // skipped
    assert_eq!(cpu.reg(2), 1); // landed here
}

#[test]
fn test_loop_countdown() {
    // MOVZ X0, #5;  SUB X0, X0, #1;  CBNZ X0, -4;  MOVZ X1, #1;  SVC #0
    let mut cpu = cpu_with(&[
        0xD28000A0, // MOVZ X0, #5
        0xD1000400, // SUB X0, X0, #1
        0xB5FFFFE0, // CBNZ X0, -4
        0xD2800021, // MOVZ X1, #1
        0xD4000001,
    ]);
    cpu.exec(100).unwrap();
    assert_eq!(cpu.reg(0), 0);
    assert_eq!(cpu.reg(1), 1);
}

#[test]
fn test_mul() {
    // MOVZ X0, #7;  MOVZ X1, #6;  MUL X2, X0, X1 (= MADD X2,X0,X1,XZR);  SVC #0
    // MADD: 1_00_11011_000_Rm_0_Ra_Rn_Rd, with Ra=XZR(31)
    let madd = 0x9B01_7C02u32; // MADD X2, X0, X1, XZR
    let mut cpu = cpu_with(&[
        0xD28000E0, // MOVZ X0, #7
        0xD28000C1, // MOVZ X1, #6
        madd, 0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 42);
}

#[test]
fn test_sdiv() {
    // MOVZ X0, #42;  MOVZ X1, #7;  SDIV X2, X0, X1;  SVC #0
    // SDIV: 1_0_0_11010110_Rm_00001_1_Rn_Rd
    let sdiv = 0x9AC10C02u32; // SDIV X2, X0, X1
    let mut cpu = cpu_with(&[
        0xD2800540, // MOVZ X0, #42
        0xD28000E1, // MOVZ X1, #7
        sdiv, 0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 6);
}

#[test]
fn test_stp_ldp() {
    // MOVZ X0, #11;  MOVZ X1, #22;  MOVZ X2, #0x200
    // STP X0, X1, [X2];  LDP X3, X4, [X2];  SVC #0
    let mut cpu = cpu_with(&[
        0xD2800160, // MOVZ X0, #11
        0xD28002C1, // MOVZ X1, #22
        0xD2804002, // MOVZ X2, #0x200
        0xA9000440, // STP X0, X1, [X2]
        0xA9401043, // LDP X3, X4, [X2]
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(3), 11);
    assert_eq!(cpu.reg(4), 22);
}

#[test]
fn test_save_load_state() {
    let mut cpu = cpu_with(&[
        0xD2800540, // MOVZ X0, #42
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    let state = cpu.save_state().unwrap();
    let mut cpu2 = arm_cpu_with_ram("test2", 65536, 0);
    cpu2.load_state(&state).unwrap();
    assert_eq!(cpu2.reg(0), 42);
    assert!(cpu2.is_halted());
}

#[test]
fn test_strb_ldrb() {
    // MOVZ X0, #0xFF;  MOVZ X1, #0x100;  STRB W0, [X1];  LDRB W2, [X1];  SVC #0
    let mut cpu = cpu_with(&[
        0xD2801FE0, // MOVZ X0, #0xFF
        0xD2802001, // MOVZ X1, #0x100
        0x39000020, // STRB W0, [X1]
        0x39400022, // LDRB W2, [X1]
        0xD4000001,
    ]);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 0xFF);
}

#[test]
fn test_jit_movz_add() {
    let mut cpu = cpu_with(&[
        0xD2800140, // MOVZ X0, #10
        0xD2800281, // MOVZ X1, #20
        0x8B010002, // ADD X2, X0, X1
        0xD4000001, // SVC #0
    ]);
    cpu.set_jit_hot_threshold(1);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 30);
    assert!(cpu.jit_stats().unwrap().0 > 0);
}

#[test]
fn test_jit_loop_countdown() {
    let mut cpu = cpu_with(&[
        0xD28000A0, // MOVZ X0, #5
        0xD1000400, // SUB X0, X0, #1
        0xB5FFFFE0, // CBNZ X0, -4
        0xD2800021, // MOVZ X1, #1
        0xD4000001, // SVC #0
    ]);
    cpu.set_jit_hot_threshold(1);
    cpu.exec(100).unwrap();
    assert_eq!(cpu.reg(0), 0);
    assert_eq!(cpu.reg(1), 1);
    assert!(cpu.jit_stats().unwrap().0 > 0);
}

#[test]
fn test_jit_sdiv_udiv() {
    let mut cpu = cpu_with(&[
        0xD2800540, // MOVZ X0, #42
        0xD28000E1, // MOVZ X1, #7
        0x9AC10C02, // SDIV X2, X0, X1
        0x9AC10803, // UDIV X3, X0, X1
        0xD4000001, // SVC #0
    ]);
    cpu.set_jit_hot_threshold(1);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 6);
    assert_eq!(cpu.reg(3), 6);
    assert!(cpu.jit_stats().unwrap().0 > 0);
}

#[test]
fn test_jit_msr_mrs() {
    let mut cpu = cpu_with(&[
        0xD2A80000, // MOVZ X0, #0x4000, LSL #16 (Z flag)
        0xD51B4200, // MSR NZCV, X0
        0xD53B4201, // MRS X1, NZCV
        0xD4000001, // SVC #0
    ]);
    cpu.set_jit_hot_threshold(1);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(1), 0x4000_0000);
    assert!(cpu.jit_stats().unwrap().0 > 0);
}

#[test]
fn test_jit_falls_back_for_unsupported_sysreg() {
    let mut cpu = cpu_with(&[
        0xD2800540, // MOVZ X0, #42
        0xD538CC02, // MRS X2, ICC_IAR1 (not in the JIT subset)
        0xD4000001, // SVC #0
    ]);
    cpu.set_jit_hot_threshold(1);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(2), 0);
}
