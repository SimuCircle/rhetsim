//! XThead vendor instruction tests.

use super::*;
use crate::helpers::*;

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
    let mut cpu = cpu_with_ram_type("thead", 8192, 0, RiscvCpuType::C908);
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
        |cpu| {
            cpu.csr_mut().mstatus |= csr::MSTATUS_FS_INITIAL;
            cpu.fregs[3] = 0x1234_5678_9ABC_DEF0;
        },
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
            cpu.csr_mut().mstatus |= csr::MSTATUS_FS_INITIAL;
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
fn test_thead_ext_lsb_gt_msb_traps() {
    let bad = th_ext_raw(2, 2, 1, 3, 7);
    let cpu = run_thead(&[bad], |cpu| {
        cpu.set_reg(1, 0x1234_5678);
        cpu.set_reg(2, 0x55);
    });
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(bad));
    assert_eq!(cpu.reg(2), 0x55, "trapping th.ext must not write rd");
}

#[test]
fn test_thead_fp_requires_fs_and_f_extension() {
    let fmv_x = th_r(0x60, 1, 3, 0); // th.fmv.x.hw x1, f3
    let fmv_f = th_r(0x50, 3, 2, 0); // th.fmv.hw.x f3, x2
    let flrw = th_idx(6, 0x08, 4, 1, 2, 2); // th.flrw f4, (x2 << 2)(x1)
    let flrd = th_idx(6, 0x0C, 5, 1, 2, 3); // th.flrd f5, (x2 << 3)(x1)

    // mstatus.FS is Off by default: all XThead FP instructions trap.
    for insn in [fmv_x, fmv_f, flrw, flrd] {
        let cpu = run_thead(&[insn], |cpu| {
            cpu.set_reg(1, 0x100);
            cpu.set_reg(2, 4);
            cpu.set_reg(3, 0x55);
            cpu.fregs[3] = 0x1234_5678_9ABC_DEF0;
        });
        assert!(cpu.is_halted(), "{insn:#010x}");
        assert_eq!(cpu.csr().mcause, 2, "{insn:#010x}");
        assert_eq!(cpu.csr().mtval, u64::from(insn), "{insn:#010x}");
        assert_eq!(cpu.reg(3), 0x55, "trapping instruction must not write rd");
        assert_eq!(
            cpu.fregs[3], 0x1234_5678_9ABC_DEF0,
            "trapping instruction must not write freg"
        );
    }

    // With FS enabled but misa.F cleared, FP remains illegal.
    let cpu = run_thead(&[fmv_x], |cpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_INITIAL;
        let misa = cpu.csr().misa & !(1 << 5);
        cpu.csr_mut().write(csr::MISA, misa);
        cpu.set_reg(3, 0x55);
        cpu.fregs[3] = 0x1234_5678_9ABC_DEF0;
    });
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(fmv_x));

    // Single precision works without D, but 8-byte fmemidx requires D.
    let cpu = run_thead(&[flrw, flrd], |cpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_INITIAL;
        let misa = cpu.csr().misa & !(1 << 3);
        cpu.csr_mut().write(csr::MISA, misa);
        cpu.set_reg(1, 0x100);
        cpu.set_reg(2, 4);
        cpu.fregs[3] = 0xFFFF_FFFF_1122_3344;
    });
    assert!(cpu.is_halted());
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(flrd));

    let fsrw = th_idx(7, 0x08, 3, 1, 2, 2); // th.fsrw f3, (x2 << 2)(x1)
    let cpu = run_thead(&[fsrw, flrw, 0x0000_0073], |cpu| {
        cpu.csr_mut().mstatus |= csr::MSTATUS_FS_INITIAL;
        let misa = cpu.csr().misa & !(1 << 3);
        cpu.csr_mut().write(csr::MISA, misa);
        cpu.set_reg(1, 0x100);
        cpu.set_reg(2, 4);
        cpu.fregs[3] = 0xFFFF_FFFF_1122_3344;
    });
    assert!(cpu.is_halted());
    assert_eq!(
        cpu.csr().mcause,
        11,
        "single-precision fmemidx must execute and reach ecall"
    );
    assert_eq!(cpu.fregs[4], 0xFFFF_FFFF_1122_3344);
}
