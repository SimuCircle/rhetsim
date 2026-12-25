//! AArch64 ISA baseline: interpreter/JIT parity and new system features.

#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::irq::TimerSource;
use rhetsim_cpu_arm::cpu::ArmCpu;
use rhetsim_cpu_arm::sysreg::DEFAULT_CNTFRQ;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use support::cpu::arm_cpu_with_ram;

fn movz(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xD280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn movk(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xF280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

struct LogicalReg {
    sf: bool,
    opc: u32,
    shift: u32,
    n: u32,
    rm: u32,
    imm6: u32,
    rn: u32,
    rd: u32,
}

fn logical_reg(op: LogicalReg) -> u32 {
    let LogicalReg {
        sf,
        opc,
        shift,
        n,
        rm,
        imm6,
        rn,
        rd,
    } = op;
    u32::from(sf) << 31
        | (opc & 3) << 29
        | 0b01010 << 24
        | (shift & 3) << 22
        | (n & 1) << 21
        | (rm & 0x1F) << 16
        | (imm6 & 0x3F) << 10
        | (rn & 0x1F) << 5
        | (rd & 0x1F)
}

fn logical_imm(sf: bool, opc: u32, n: u32, immr: u32, imms: u32, rn: u32, rd: u32) -> u32 {
    u32::from(sf) << 31
        | (opc & 3) << 29
        | 0b100100 << 23
        | (n & 1) << 22
        | (immr & 0x3F) << 16
        | (imms & 0x3F) << 10
        | (rn & 0x1F) << 5
        | (rd & 0x1F)
}

fn ldxr(size: u8, rt: u32, rn: u32, acquire: bool) -> u32 {
    let size_code = match size {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    (size_code << 30)
        | 0x0800_0000
        | (1 << 22)
        | (31 << 16)
        | (u32::from(acquire) << 15)
        | (31 << 10)
        | (rn << 5)
        | rt
}

fn stxr(size: u8, rs: u32, rt: u32, rn: u32, release: bool) -> u32 {
    let size_code = match size {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    (size_code << 30)
        | 0x0800_0000
        | (rs << 16)
        | (u32::from(release) << 15)
        | (31 << 10)
        | (rn << 5)
        | rt
}

fn ldar(size: u8, rt: u32, rn: u32) -> u32 {
    let size_code = match size {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    (size_code << 30)
        | 0x0800_0000
        | (1 << 23)
        | (1 << 22)
        | (31 << 16)
        | (1 << 15)
        | (31 << 10)
        | (rn << 5)
        | rt
}

fn stlr(size: u8, rt: u32, rn: u32) -> u32 {
    let size_code = match size {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    (size_code << 30)
        | 0x0800_0000
        | (1 << 23)
        | (31 << 16)
        | (1 << 15)
        | (31 << 10)
        | (rn << 5)
        | rt
}

fn mrs(rt: u32, sysreg: u16) -> u32 {
    0xD520_0000 | (u32::from(sysreg) << 5) | rt
}

fn msr(sysreg: u16, rt: u32) -> u32 {
    0xD500_0000 | (u32::from(sysreg) << 5) | rt
}

fn wfi() -> u32 {
    0xD503_207F
}

fn sub_imm(rd: u32, rn: u32, imm12: u32) -> u32 {
    0xD100_0000 | ((imm12 & 0xFFF) << 10) | (rn << 5) | rd
}

fn cbnz(rt: u32, imm19: i32) -> u32 {
    0xB500_0000 | (((imm19 as u32) & 0x7FFFF) << 5) | rt
}

fn image(insns: &[u32]) -> Vec<u8> {
    insns.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn cpu_with(insns: &[u32], jit: bool) -> ArmCpu {
    let mut cpu = arm_cpu_with_ram("isa", 65536, 0);
    cpu.load_binary(&image(insns), 0);
    cpu.set_pc(0);
    if jit {
        cpu.set_jit_hot_threshold(1);
        cpu.set_jit_enabled(true);
    } else {
        cpu.set_jit_enabled(false);
    }
    cpu
}

fn run_pair(insns: &[u32]) -> (ArmCpu, ArmCpu) {
    let mut interp = cpu_with(insns, false);
    interp.exec(2000).unwrap();
    let mut jit = cpu_with(insns, true);
    jit.exec(2000).unwrap();
    assert!(
        interp.is_waiting_for_interrupt(),
        "interpreter did not stop at WFI pc={:#x}",
        interp.pc()
    );
    assert!(
        jit.is_waiting_for_interrupt(),
        "JIT run did not stop at WFI pc={:#x}",
        jit.pc()
    );
    for reg in 0..31 {
        assert_eq!(
            jit.reg(reg),
            interp.reg(reg),
            "x{reg}: jit={:#x} interp={:#x}",
            jit.reg(reg),
            interp.reg(reg)
        );
    }
    assert_eq!(jit.sp(), interp.sp(), "sp");
    assert_eq!(jit.pc(), interp.pc(), "pc");
    assert_eq!(jit.nzcv(), interp.nzcv(), "nzcv");
    (interp, jit)
}

#[test]
fn w_divide_ignores_high_bits_in_both_engines() {
    let insns = [
        movz(0, 1, 32), // X0 = 0x1_0000_0000 (W0 = 0)
        movz(1, 2, 0),  // X1 = 2
        0x1AC1_0C02,    // SDIV W2, W0, W1
        0x1AC1_0803,    // UDIV W3, W0, W1
        movz(5, 0xFFFE, 0),
        movk(5, 0xFFFF, 16),
        movk(5, 0xFFFF, 32),
        movk(5, 0xABCD, 48), // X5 = 0xABCD_FFFF_FFFF_FFFE (W5 = -2)
        movz(6, 2, 0),
        0x1AC6_0CA7, // SDIV W7, W5, W6
        0x1AC6_08A8, // UDIV W8, W5, W6
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(2), 0);
        assert_eq!(cpu.reg(3), 0);
        assert_eq!(cpu.reg(7), 0x0000_0000_FFFF_FFFF);
        assert_eq!(cpu.reg(8), 0x7FFF_FFFF);
    }
    assert!(jit.jit_stats().unwrap().0 > 0);
}

#[test]
fn w_shifts_mask_operands_and_sign_extend_asr() {
    let insns = [
        movz(0, 1, 32), // X0 = 0x1_0000_0000 (W0 = 0)
        movz(1, 1, 0),
        0x1AC1_2002, // LSLV W2, W0, W1
        0x1AC1_2403, // LSRV W3, W0, W1
        0x1AC1_2804, // ASRV W4, W0, W1
        movz(5, 0x8000, 16),
        movk(5, 1, 32), // X5 = 0x1_8000_0000 (W5 = 0x8000_0000)
        movz(6, 1, 0),
        0x1AC6_24A7, // LSRV W7, W5, W6
        0x1AC6_28A8, // ASRV W8, W5, W6
        0x1AC6_20A9, // LSLV W9, W5, W6
        logical_reg(LogicalReg {
            sf: false,
            opc: 1,
            shift: 1,
            n: 0,
            rm: 5,
            imm6: 1,
            rn: 31,
            rd: 10,
        }), // ORR W10, WZR, W5, LSR #1
        logical_reg(LogicalReg {
            sf: false,
            opc: 1,
            shift: 2,
            n: 0,
            rm: 5,
            imm6: 1,
            rn: 31,
            rd: 11,
        }), // ORR W11, WZR, W5, ASR #1
        logical_reg(LogicalReg {
            sf: false,
            opc: 1,
            shift: 0,
            n: 0,
            rm: 5,
            imm6: 1,
            rn: 31,
            rd: 12,
        }), // ORR W12, WZR, W5, LSL #1
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(2), 0);
        assert_eq!(cpu.reg(3), 0);
        assert_eq!(cpu.reg(4), 0);
        assert_eq!(cpu.reg(7), 0x4000_0000);
        assert_eq!(cpu.reg(8), 0xC000_0000);
        assert_eq!(cpu.reg(9), 0);
        assert_eq!(cpu.reg(10), 0x4000_0000);
        assert_eq!(cpu.reg(11), 0xC000_0000);
        assert_eq!(cpu.reg(12), 0);
    }
    assert!(jit.jit_stats().unwrap().0 > 0);
}

#[test]
fn logical_immediate_r31_is_xzr_not_sp() {
    let insns = [
        movz(0, 0xAB, 0),
        logical_imm(true, 0, 1, 0, 7, 0, 31), // AND XZR, X0, #0xff
        logical_imm(true, 1, 1, 0, 7, 0, 31), // ORR XZR, X0, #0xff
        logical_imm(true, 2, 1, 0, 7, 0, 31), // EOR XZR, X0, #0xff
        logical_imm(false, 0, 0, 0, 7, 0, 31), // AND WZR, W0, #0xff
        movz(0, 0, 0),
        logical_imm(true, 3, 1, 0, 7, 0, 31), // ANDS XZR, X0, #0xff -> Z=1
        wfi(),
    ];
    let mut interp = cpu_with(&insns, false);
    interp.set_sp(0x1234_5678);
    interp.exec(100).unwrap();
    let mut jit = cpu_with(&insns, true);
    jit.set_sp(0x1234_5678);
    jit.exec(100).unwrap();
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.sp(), 0x1234_5678);
        assert_eq!(cpu.nzcv(), 0x4000_0000);
    }
    assert_eq!(jit.sp(), interp.sp());
    assert_eq!(jit.nzcv(), interp.nzcv());
}

#[test]
fn exclusive_ldxr_stxr_ldar_stlr_and_barriers() {
    let insns = [
        movz(1, 0x100, 0),
        movz(0, 42, 0),
        0xF900_0020, // STR X0, [X1]
        ldxr(8, 2, 1, false),
        0x9100_0442,             // ADD X2, X2, #1
        stxr(8, 3, 2, 1, false), // STXR W3, X2, [X1]
        stxr(8, 4, 2, 1, false), // second STXR fails: W4 = 1
        0xD503_3F5F,             // CLREX
        ldxr(8, 5, 1, true),     // LDAXR X5, [X1]
        0xD503_3F5F,             // CLREX
        stxr(8, 6, 5, 1, true),  // STLXR W6, X5, [X1] fails
        movz(0, 77, 0),
        stlr(8, 0, 1), // STLR X0, [X1]
        ldar(8, 7, 1), // LDAR X7, [X1]
        0xD503_3F9F,   // DSB SY
        0xD503_3FBF,   // DMB SY
        0xD503_3FDF,   // ISB
        0xD503_207F,   // WFI
        wfi(),
    ];
    let (interp, _jit) = run_pair(&insns);
    assert_eq!(interp.reg(3), 0, "first STXR succeeds");
    assert_eq!(interp.reg(4), 1, "second STXR fails");
    assert_eq!(interp.reg(5), 43);
    assert_eq!(interp.reg(6), 1, "STXR after CLREX fails");
    assert_eq!(interp.reg(7), 77);
    assert_eq!(interp.read_memory(0x100, 8), 77);
}

#[test]
fn exclusive_store_fails_when_memory_changed_since_load_exclusive() {
    let insns = [
        movz(1, 0x100, 0),
        movz(0, 10, 0),
        0xF900_0020,          // STR X0, [X1]
        ldxr(8, 2, 1, false), // LDAXR/LL: X2 = 10
        movz(0, 42, 0),
        stxr(8, 3, 0, 1, false), // STXR W3, X0, [X1]
        ldxr(8, 4, 1, false),
        movz(0, 77, 0),
        stxr(8, 5, 0, 1, false),
        wfi(),
    ];
    let mut cpu = cpu_with(&insns, false);
    cpu.exec(4).unwrap();
    assert_eq!(cpu.pc(), 16);
    assert_eq!(cpu.reg(2), 10, "load-exclusive observed initial value");
    assert_eq!(cpu.read_memory(0x100, 8), 10);

    // Model another hart's store landing after the load-exclusive: the
    // reservation must be rejected by the compare-and-swap on STXR.
    cpu.mem_write(0x100, 8, 99).unwrap();
    cpu.exec(2).unwrap();
    assert_eq!(cpu.pc(), 24);
    assert_eq!(cpu.reg(3), 1, "STXR reports failure");
    assert_eq!(cpu.read_memory(0x100, 8), 99, "failing STXR must not store");

    // A fresh load-exclusive/store-exclusive pair succeeds.
    cpu.exec(3).unwrap();
    assert_eq!(cpu.pc(), 36);
    assert_eq!(cpu.reg(4), 99);
    assert_eq!(cpu.reg(5), 0, "fresh STXR succeeds");
    assert_eq!(cpu.read_memory(0x100, 8), 77);
}

#[test]
fn daif_immediate_and_wfi_stops_at_boundary() {
    let insns = [
        0xD503_42DF, // MSR DAIFSet, #2 (mask IRQ)
        mrs(1, rhetsim_cpu_arm::sysreg::SYSREG_DAIF),
        0xD503_42FF, // MSR DAIFClr, #2
        mrs(2, rhetsim_cpu_arm::sysreg::SYSREG_DAIF),
        wfi(),
        movz(3, 7, 0),
        wfi(),
    ];
    let mut interp = cpu_with(&insns, false);
    let mut jit = cpu_with(&insns, true);
    interp.exec(100).unwrap();
    jit.exec(100).unwrap();
    for cpu in [&mut interp, &mut jit] {
        assert_eq!(cpu.reg(1), 0x80);
        assert_eq!(cpu.reg(2), 0);
        assert_eq!(cpu.reg(3), 0, "WFI must stop the slice");
        assert_eq!(cpu.pc(), 20);
        assert!(cpu.is_waiting_for_interrupt());
        // With no wake source, WFI is architecturally a NOP on resume.
        cpu.resume_from_wfi();
        cpu.exec(100).unwrap();
        assert_eq!(cpu.reg(3), 7);
        assert_eq!(cpu.pc(), 28);
    }
    assert_eq!(jit.pc(), interp.pc());
    assert_eq!(jit.reg(3), interp.reg(3));
}

#[test]
fn generic_timer_counter_cval_ctl_and_tval() {
    let insns = [
        mrs(0, rhetsim_cpu_arm::sysreg::SYSREG_CNTFRQ_EL0),
        mrs(1, rhetsim_cpu_arm::sysreg::SYSREG_CNTPCT_EL0),
        movz(3, 100, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_CNTP_CVAL_EL0, 3),
        movz(4, 1, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_CNTP_CTL_EL0, 4),
        mrs(5, rhetsim_cpu_arm::sysreg::SYSREG_CNTP_CTL_EL0),
        movz(6, 100, 0),
        sub_imm(6, 6, 1),
        cbnz(6, -1),
        mrs(7, rhetsim_cpu_arm::sysreg::SYSREG_CNTP_CTL_EL0),
        mrs(8, rhetsim_cpu_arm::sysreg::SYSREG_CNTP_CVAL_EL0),
        movz(9, 50, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_CNTP_TVAL_EL0, 9),
        mrs(10, rhetsim_cpu_arm::sysreg::SYSREG_CNTP_TVAL_EL0),
        wfi(),
    ];
    let mut cpu = cpu_with(&insns, false);
    cpu.exec(1000).unwrap();
    assert_eq!(cpu.reg(0), DEFAULT_CNTFRQ);
    assert!(cpu.reg(1) > 0);
    assert_eq!(cpu.reg(5) & 0x4, 0, "timer not expired yet");
    assert_eq!(cpu.reg(7) & 0x7, 0x5, "ENABLE and ISTATUS set");
    assert_eq!(cpu.reg(8), 100);
    // TVAL read returns a 32-bit countdown value near 50.
    let tval = cpu.reg(10) as u32 as i32;
    assert!((0..=50).contains(&tval), "unexpected TVAL {tval}");
}

struct FixedTimer(Arc<AtomicU64>);

impl TimerSource for FixedTimer {
    fn time_ticks(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[test]
fn generic_timer_uses_wired_timer_source() {
    let ticks = Arc::new(AtomicU64::new(0x1234));
    let mut cpu = cpu_with(
        &[
            mrs(0, rhetsim_cpu_arm::sysreg::SYSREG_CNTPCT_EL0),
            mrs(1, rhetsim_cpu_arm::sysreg::SYSREG_CNTVCT_EL0),
            wfi(),
        ],
        false,
    );
    cpu.wire_timer_source(Arc::new(FixedTimer(ticks.clone())));
    ticks.store(0x5678, Ordering::Relaxed);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(0), 0x5678);
    assert_eq!(cpu.reg(1), 0x5678);
    assert_eq!(cpu.timer_ticks(), Some(0x5678));
}

#[test]
fn el1_sysreg_file_roundtrips_core_registers() {
    use rhetsim_cpu_arm::sysreg::*;
    let insns = [
        movz(1, 0x2000, 0),
        msr(SYSREG_SCTLR_EL1, 1),
        mrs(2, SYSREG_SCTLR_EL1),
        msr(SYSREG_VBAR_EL1, 1),
        mrs(3, SYSREG_VBAR_EL1),
        msr(SYSREG_MAIR_EL1, 1),
        mrs(4, SYSREG_MAIR_EL1),
        msr(SYSREG_CPACR_EL1, 1),
        mrs(5, SYSREG_CPACR_EL1),
        msr(SYSREG_TTBR1_EL1, 1),
        mrs(6, SYSREG_TTBR1_EL1),
        msr(SYSREG_ESR_EL1, 1),
        mrs(7, SYSREG_ESR_EL1),
        msr(SYSREG_FAR_EL1, 1),
        mrs(8, SYSREG_FAR_EL1),
        msr(SYSREG_ELR_EL1, 1),
        mrs(9, SYSREG_ELR_EL1),
        msr(SYSREG_SPSR_EL1, 1),
        mrs(10, SYSREG_SPSR_EL1),
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    for cpu in [&interp, &jit] {
        for reg in 2..=10 {
            assert_eq!(cpu.reg(reg), 0x2000, "x{reg}");
        }
    }
}

#[test]
fn spsel_selects_sp_el0_or_sp_el1_bank() {
    let insns = [
        movz(1, 0x100, 0),
        movz(0, 0, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_SPSEL, 0),
        0x9100_003F, // ADD SP, X1, #0 (SP_EL0 = 0x100)
        mrs(2, rhetsim_cpu_arm::sysreg::SYSREG_SPSEL),
        movz(0, 1, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_SPSEL, 0),
        mrs(3, rhetsim_cpu_arm::sysreg::SYSREG_SPSEL),
        0x9100_03E4, // ADD X4, SP, #0 (SP_EL1 = 0x200)
        wfi(),
    ];
    let mut interp = cpu_with(&insns, false);
    interp.set_sp(0x200);
    interp.exec(100).unwrap();
    let mut jit = cpu_with(&insns, true);
    jit.set_sp(0x200);
    jit.exec(100).unwrap();
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(2), 0);
        assert_eq!(cpu.reg(3), 1);
        assert_eq!(cpu.reg(4), 0x200);
        assert_eq!(cpu.sp(), 0x200);
    }
}

#[test]
fn ldxr_decode_roundtrip() {
    use rhetsim_cpu_arm::decode::{decode, Instruction};
    assert_eq!(
        decode(0xC85F7C20),
        Instruction::Ldxr {
            size: 8,
            rt: 0,
            rn: 1,
            acquire: false
        }
    );
    assert_eq!(
        decode(0xC8027C20),
        Instruction::Stxr {
            size: 8,
            rs: 2,
            rt: 0,
            rn: 1,
            release: false
        }
    );
}

#[test]
fn bitfield_extract_carry_conditional_and_signed_loads() {
    let insns = [
        0xD28A_CF01, // MOVZ X1, #0x5678
        0xF2A2_4681, // MOVK X1, #0x1234, LSL #16 -> 0x12345678
        0xD280_1562, // MOVZ X2, #0xab
        0xD344_2C23, // UBFX X3, X1, #4, #8
        0x937C_1C44, // SBFIZ X4, X2, #4, #8
        0xB378_0C41, // BFI X1, X2, #8, #4 -> 0x12345b78
        0x93C2_4025, // EXTR X5, X1, X2, #16
        0x93C1_2026, // ROR X6, X1, #8
        0xEB08_011F, // CMP X8, X8 -> C=1
        0x9A02_0029, // ADC X9, X1, X2
        0xEB01_005F, // CMP X2, X1 -> C=0, N=1
        0xDA02_002A, // SBC X10, X1, X2
        0x9A82_402B, // CSEL X11, X1, X2, MI
        0x9A82_542C, // CSINC X12, X1, X2, PL
        0xDA82_402D, // CSINV X13, X1, X2, MI
        0xDA82_542E, // CSNEG X14, X1, X2, PL
        0xFA45_0823, // CCMP X1, #5, #3, EQ (false)
        0xD53B_420F, // MRS X15, NZCV
        0xD280_0030, // MOVZ X16, #1 (bit 2 clear)
        0x3610_0050, // TBZ W16, #2, +8
        0xD281_75B1, // skipped MOVZ X17, #0xbad
        0xD28C_01B2, // MOVZ X18, #0x600d
        0x3708_0070, // TBNZ W16, #1, +12 (not taken)
        0xD282_4693, // MOVZ X19, #0x1234
        0x1400_0002, // B +8
        0xD281_75B3, // skipped MOVZ X19, #0xbad
        0xD284_0014, // MOVZ X20, #0x2000
        0xD280_1015, // MOVZ X21, #0x80
        0x3900_0295, // STRB W21, [X20]
        0xD29F_EFF5, // MOVZ X21, #0xff7f
        0x7900_0695, // STRH W21, [X20, #2]
        0xD290_0015, // MOVZ X21, #0x8000
        0xF2BF_FFF5, // MOVK X21, #0xffff, LSL #16
        0xB900_0695, // STR W21, [X20, #4]
        0x3980_0296, // LDRSB X22, [X20]
        0x7980_0697, // LDRSH X23, [X20, #2]
        0xB980_0698, // LDRSW X24, [X20, #4]
        0x39C0_0299, // LDRSB W25, [X20]
        0xD280_003A, // MOVZ X26, #1
        0x78BA_7A9B, // LDRSH X27, [X20, X26, LSL #1]
        0xD280_0B5C, // MOVZ X28, #0x5a
        0xB800_8A9C, // STTR W28, [X20, #8]
        0xB840_8A80, // LDTR W0, [X20, #8]
        wfi(),
    ];
    let mut cpu = cpu_with(&insns, false);
    cpu.exec(1000).unwrap();
    assert!(cpu.is_waiting_for_interrupt());
    assert_eq!(cpu.reg(3), 0x67, "UBFX");
    assert_eq!(cpu.reg(4), 0xFFFF_FFFF_FFFF_FAB0, "SBFIZ");
    assert_eq!(cpu.reg(5), 0x5B78_0000_0000_0000, "EXTR");
    assert_eq!(cpu.reg(6), 0x7800_0000_0012_345B, "ROR alias");
    assert_eq!(cpu.reg(9), 0x1234_5C24, "ADC with carry-in 1");
    assert_eq!(cpu.reg(10), 0x1234_5ACC, "SBC with borrow");
    assert_eq!(cpu.reg(11), 0x1234_5B78, "CSEL MI taken");
    assert_eq!(cpu.reg(12), 0xAC, "CSINC PL not taken");
    assert_eq!(cpu.reg(13), 0x1234_5B78, "CSINV MI taken");
    assert_eq!(cpu.reg(14), 0xFFFF_FFFF_FFFF_FF55, "CSNEG PL not taken");
    assert_eq!(cpu.reg(15), 0x3000_0000, "CCMP false writes NZCV");
    assert_eq!(cpu.reg(17), 0, "TBZ taken skips instruction");
    assert_eq!(cpu.reg(18), 0x600D);
    assert_eq!(cpu.reg(19), 0x1234, "TBNZ not taken");
    assert_eq!(cpu.reg(22), 0xFFFF_FFFF_FFFF_FF80, "LDRSB X");
    assert_eq!(cpu.reg(23), 0xFFFF_FFFF_FFFF_FF7F, "LDRSH X");
    assert_eq!(cpu.reg(24), 0xFFFF_FFFF_FFFF_8000, "LDRSW X");
    assert_eq!(cpu.reg(25), 0x0000_0000_FFFF_FF80, "LDRSB W");
    assert_eq!(cpu.reg(27), 0xFFFF_FFFF_FFFF_FF7F, "LDRSH register offset");
    assert_eq!(cpu.reg(0), 0x5A, "LDTR/STTR roundtrip");
}

fn esr_ec_iss(cpu: &ArmCpu) -> (u64, u64) {
    let esr = cpu.sysregs.esr_el1;
    ((esr >> 26) & 0x3F, esr & 0x3F)
}

#[test]
fn bus_errors_raise_synchronous_external_aborts() {
    let ldr = 0xF940_0000 | (1 << 5) | 2; // ldr x2, [x1]
    let str_ = 0xF900_0000 | (1 << 5) | 2; // str x2, [x1]
    for (insn, wr) in [(ldr, 0u64), (str_, 1u64)] {
        for jit in [false, true] {
            // DRAM is mapped at 0x1000..0x2000; X1 = 0x2000 is unmapped.
            let mut cpu = arm_cpu_with_ram("bus-fault", 0x1000, 0x1000);
            cpu.load_binary(&image(&[movz(1, 0x2000, 0), insn]), 0);
            // Vector to a mapped self-loop so the abort state is not
            // overwritten by a second fetch abort at the zero vector.
            cpu.load_binary(&0x1400_0000u32.to_le_bytes(), 0x200);
            cpu.sysregs.vbar_el1 = 0x1000;
            cpu.set_pc(0x1000);
            cpu.set_jit_hot_threshold(1);
            cpu.set_jit_enabled(jit);
            cpu.exec(100).unwrap();
            let (ec, fsc) = esr_ec_iss(&cpu);
            assert_eq!(ec, 0x25, "data abort from current EL, jit={jit}");
            assert_eq!(fsc, 0x10, "synchronous external abort, jit={jit}");
            assert_eq!(cpu.sysregs.far_el1, 0x2000, "jit={jit}");
            assert_eq!((cpu.sysregs.esr_el1 >> 6) & 1, wr, "WnR, jit={jit}");
            assert_eq!(cpu.sysregs.elr_el1, 0x1004, "jit={jit}");
            assert_eq!(cpu.pc(), 0x1200, "sync vector, jit={jit}");
            assert_eq!(cpu.reg(2), 0, "jit={jit}");
        }
    }
}

#[test]
fn instruction_fetch_bus_error_raises_instruction_abort() {
    for jit in [false, true] {
        let mut cpu = arm_cpu_with_ram("fetch-fault", 0x1000, 0x1000);
        cpu.load_binary(&0x1400_0000u32.to_le_bytes(), 0x200);
        cpu.sysregs.vbar_el1 = 0x1000;
        cpu.set_pc(0x2000);
        cpu.set_jit_hot_threshold(1);
        cpu.set_jit_enabled(jit);
        cpu.exec(10).unwrap();
        let (ec, fsc) = esr_ec_iss(&cpu);
        assert_eq!(ec, 0x21, "instruction abort from current EL, jit={jit}");
        assert_eq!(fsc, 0x10, "jit={jit}");
        assert_eq!(cpu.sysregs.far_el1, 0x2000, "jit={jit}");
        assert_eq!(cpu.sysregs.elr_el1, 0x2000, "jit={jit}");
        assert_eq!(cpu.pc(), 0x1200, "sync vector, jit={jit}");
    }
}

#[test]
fn vbar_write_masks_low_bits_in_both_engines() {
    let insns = [
        movz(0, 0x7FF, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_VBAR_EL1, 0),
        mrs(1, rhetsim_cpu_arm::sysreg::SYSREG_VBAR_EL1),
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(1), 0, "RES0 low bits read back as zero");
        assert_eq!(cpu.sysregs.vbar_el1, 0);
        assert_eq!(cpu.pc(), 16);
    }
}

#[test]
fn eret_with_reserved_spsr_mode_traps_identically_in_jit_and_interpreter() {
    let insns = [
        movz(0, 0x1000, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_VBAR_EL1, 0),
        movz(0, 1, 0), // reserved SPSR mode 1
        msr(rhetsim_cpu_arm::sysreg::SYSREG_SPSR_EL1, 0),
        movz(0, 0x100, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_ELR_EL1, 0),
        0xD69F_03E0, // ERET at pc 0x18
    ];
    let mut interp = cpu_with(&insns, false);
    interp.load_binary(&wfi().to_le_bytes(), 0x1200);
    let mut jit = cpu_with(&insns, true);
    jit.load_binary(&wfi().to_le_bytes(), 0x1200);
    interp.exec(100).unwrap();
    jit.exec(100).unwrap();
    for cpu in [&interp, &jit] {
        assert!(cpu.is_waiting_for_interrupt());
        assert_eq!(cpu.pc(), 0x1204, "sync vector ran WFI handler");
        assert_eq!(cpu.sysregs.elr_el1, 0x18, "ELR = faulting ERET");
        assert_eq!((cpu.sysregs.esr_el1 >> 26) & 0x3F, 0, "EC = unknown");
        assert_ne!(cpu.sysregs.esr_el1 & (1 << 25), 0, "IL set");
    }
    for reg in 0..31 {
        assert_eq!(jit.reg(reg), interp.reg(reg), "x{reg}");
    }
    assert_eq!(jit.sysregs.esr_el1, interp.sysregs.esr_el1);
    assert_eq!(jit.sysregs.elr_el1, interp.sysregs.elr_el1);
}

#[test]
fn eret_with_valid_spsr_mode_matches_in_jit_and_interpreter() {
    let insns = [
        movz(0, 0x1000, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_VBAR_EL1, 0),
        movz(0, 5, 0), // EL1h
        msr(rhetsim_cpu_arm::sysreg::SYSREG_SPSR_EL1, 0),
        movz(0, 0x20, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_ELR_EL1, 0),
        0xD69F_03E0, // ERET at 0x18
    ];
    let mut interp = cpu_with(&insns, false);
    interp.load_binary(&image(&[movz(1, 7, 0), wfi()]), 0x20);
    let mut jit = cpu_with(&insns, true);
    jit.load_binary(&image(&[movz(1, 7, 0), wfi()]), 0x20);
    interp.exec(100).unwrap();
    jit.exec(100).unwrap();
    for cpu in [&interp, &jit] {
        assert!(cpu.is_waiting_for_interrupt());
        assert_eq!(cpu.reg(1), 7);
        assert_eq!(cpu.pc(), 0x28);
    }
    assert_eq!(jit.pc(), interp.pc());
    assert!(jit.jit_stats().is_some_and(|(compiled, _, _)| compiled > 0));
}

#[test]
fn dc_zva_misaligned_traps_in_both_engines_without_zeroing() {
    let insns = [
        movz(0, 0x1000, 0),
        msr(rhetsim_cpu_arm::sysreg::SYSREG_VBAR_EL1, 0),
        movz(0, 0x4004, 0),
        0xD50B_7420, // DC ZVA, X0 (misaligned by 4)
    ];
    for jit_enabled in [false, true] {
        let mut cpu = cpu_with(&insns, jit_enabled);
        cpu.load_binary(&wfi().to_le_bytes(), 0x1200);
        for offset in 0..64u64 {
            cpu.mem_write(0x4000 + offset, 1, 0xA5).unwrap();
        }
        cpu.exec(100).unwrap();
        assert!(cpu.is_waiting_for_interrupt(), "jit={jit_enabled}");
        assert_eq!(cpu.pc(), 0x1204, "jit={jit_enabled}");
        assert_eq!(
            (cpu.sysregs.esr_el1 >> 26) & 0x3F,
            0x25,
            "jit={jit_enabled}"
        );
        assert_eq!(cpu.sysregs.esr_el1 & 0x3F, 0x21, "alignment fault");
        assert_eq!(cpu.sysregs.far_el1, 0x4004);
        for offset in 0..64u64 {
            assert_eq!(
                cpu.mem_read(0x4000 + offset, 1).unwrap(),
                0xA5,
                "byte {offset}"
            );
        }
        if jit_enabled {
            assert!(cpu.jit_stats().is_some_and(|(compiled, _, _)| compiled > 0));
        }
    }
}

#[test]
fn wfe_does_not_park_like_wfi() {
    let insns = [
        0xD503_205F, // WFE (no-op in the absence of an event register model)
        movz(1, 7, 0),
        wfi(),
    ];
    let (interp, jit) = run_pair(&insns);
    for cpu in [&interp, &jit] {
        assert_eq!(cpu.reg(1), 7);
        assert_eq!(cpu.pc(), 12);
        assert!(cpu.is_waiting_for_interrupt());
    }
}

#[test]
fn jit_exec_respects_small_step_budgets() {
    let mut insns = vec![0x9100_0421u32; 16]; // ADD X1, X1, #1
    insns.push(wfi());
    let mut cpu = cpu_with(&insns, true);
    let mut retired = 0u64;
    for budget in [1u64, 2, 3, 4, 5, 1, 9, 2, 4] {
        if cpu.is_waiting_for_interrupt() {
            break;
        }
        let ran = cpu.exec(budget).expect("budgeted exec");
        assert!(
            ran <= budget,
            "exec({budget}) retired {ran} instructions (block overshoot)"
        );
        retired += ran;
    }
    assert_eq!(retired, 17, "all 16 addi + wfi must retire once");
    assert!(cpu.is_waiting_for_interrupt());
    assert_eq!(cpu.reg(1), 16);
}

#[test]
fn jit_svc_refetch_failure_reports_instruction_abort() {
    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base("dram0", 4096, 0));
    let bus = rhetsim_core::bus::mem_bus::MemBus::new("svc-refetch-bus");
    bus.map_dynamic(
        dram as Arc<dyn rhetsim_core::mem::MemTarget>,
        0,
        rhetsim_core::mem::MemAttrs::rw(),
        None,
    )
    .expect("map dynamic code page");
    let bus = Arc::new(bus);
    let mut cpu = ArmCpu::with_bus("svc-refetch", Arc::clone(&bus), 0);
    cpu.set_jit_enabled(true);
    cpu.set_jit_hot_threshold(1);
    cpu.sysregs.vbar_el1 = 0;
    cpu.load_binary(&0xD400_0001u32.to_le_bytes(), 0); // SVC #0
    cpu.set_pc(0);

    cpu.exec(1).expect("first SVC execution");
    assert_eq!((cpu.sysregs.esr_el1 >> 26) & 0x3F, 0x15, "SVC syndrome");
    assert_eq!(cpu.pc(), 0x200, "SVC vectors to EL1h sync entry");

    // Unmap the code page while the compiled SVC block is still cached.
    // Re-entering it must re-fetch the instruction and surface a fetch access
    // fault instead of silently decoding a zero word as Undefined.
    bus.unmap_dynamic(0).expect("unmap code page");
    cpu.set_pc(0);
    cpu.sysregs.far_el1 = 0;
    cpu.exec(1).expect("faulting SVC refetch");
    assert_eq!(
        (cpu.sysregs.esr_el1 >> 26) & 0x3F,
        0x21,
        "instruction abort from current EL"
    );
    assert_eq!(cpu.sysregs.far_el1, 0);
    assert_ne!((cpu.sysregs.esr_el1 >> 26) & 0x3F, 0x00, "not Undefined");
}

/// Deterministic xorshift64 generator for the ARM interpreter/JIT difftest.
struct DiffRng(u64);

impl DiffRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n)) as u32
    }

    fn reg(&mut self) -> u32 {
        1 + self.pick(15)
    }

    fn bit(&mut self) -> bool {
        self.next() & 1 != 0
    }
}

fn add_sub_reg(rd: u32, rn: u32, rm: u32, shift: u32, amount: u32, sub: bool, flags: bool) -> u32 {
    0x8B00_0000
        | (u32::from(sub) << 30)
        | (u32::from(flags) << 29)
        | ((shift & 3) << 22)
        | ((rm & 0x1F) << 16)
        | ((amount & 0x3F) << 10)
        | ((rn & 0x1F) << 5)
        | (rd & 0x1F)
}

fn diff_logical_reg(rd: u32, rn: u32, rm: u32, shift: u32, amount: u32, opc: u32) -> u32 {
    0x8A00_0000
        | ((opc & 3) << 29)
        | ((shift & 3) << 22)
        | ((rm & 0x1F) << 16)
        | ((amount & 0x3F) << 10)
        | ((rn & 0x1F) << 5)
        | (rd & 0x1F)
}

fn dp3(rd: u32, rn: u32, rm: u32, ra: u32, sub: bool) -> u32 {
    0x9B00_0000
        | ((rm & 0x1F) << 16)
        | (u32::from(sub) << 15)
        | ((ra & 0x1F) << 10)
        | ((rn & 0x1F) << 5)
        | (rd & 0x1F)
}

fn dp2(rd: u32, rn: u32, rm: u32, opcode: u32) -> u32 {
    0x9AC0_0000 | ((opcode & 0x3F) << 10) | ((rm & 0x1F) << 16) | ((rn & 0x1F) << 5) | (rd & 0x1F)
}

fn ldr_str_uoff(rt: u32, rn: u32, offset: u32, load: bool) -> u32 {
    0xF900_0000
        | (u32::from(load) << 22)
        | (((offset / 8) & 0xFFF) << 10)
        | ((rn & 0x1F) << 5)
        | (rt & 0x1F)
}

fn bitmask_imm_pattern(bits: u32, ones: u32) -> (u32, u32) {
    // Encoding for a repeated-bitmask immediate: size 64, N=1, all-ones run.
    let imms = if ones >= 64 { 63 } else { ones - 1 };
    let immr = 64 - bits;
    (immr & 0x3F, imms & 0x3F)
}

fn diff_logical_imm(rn: u32, rd: u32, opc: u32, immr: u32, imms: u32) -> u32 {
    0x9200_0000
        | ((opc & 3) << 29)
        | ((immr & 0x3F) << 16)
        | ((imms & 0x3F) << 10)
        | ((rn & 0x1F) << 5)
        | (rd & 0x1F)
}

fn difftest_program(seed: u64) -> Vec<u32> {
    let mut rng = DiffRng::new(seed);
    let mut insns = Vec::new();
    // Seed every data register with a full 64-bit value.
    for reg in 1..=15u32 {
        let value = rng.next();
        insns.push(movz(reg, (value & 0xFFFF) as u32, 0));
        for lane in 1..=3u32 {
            insns.push(movk(
                reg,
                ((value >> (lane * 16)) & 0xFFFF) as u32,
                lane * 16,
            ));
        }
    }
    // x20 = scratch base 0x2000.
    insns.push(movz(20, 0x2000, 0));
    let (immr_and, imms_and) = bitmask_imm_pattern(64, 8);
    for _ in 0..160 {
        let rd = rng.reg();
        let rn = rng.reg();
        let rm = rng.reg();
        let insn = match rng.pick(12) {
            0 => add_sub_reg(rd, rn, rm, 0, rng.pick(64), rng.bit(), rng.bit()),
            1 => add_sub_reg(rd, rn, rm, 1, rng.pick(64), rng.bit(), rng.bit()),
            2 => add_sub_reg(rd, rn, rm, 2, rng.pick(64), rng.bit(), rng.bit()),
            3 => diff_logical_reg(rd, rn, rm, rng.pick(3), rng.pick(64), rng.pick(3)),
            4 => 0x9100_0000 | (rng.pick(4096) << 10) | (rn << 5) | rd, // ADD Xd, Xn, #imm
            5 => 0xD100_0000 | (rng.pick(4096) << 10) | (rn << 5) | rd, // SUB Xd, Xn, #imm
            6 => dp3(rd, rn, rm, rng.reg(), rng.bit()),
            7 => {
                let opcode = match rng.pick(3) {
                    0 => 0b001000,
                    1 => 0b001001,
                    _ => 0b001010,
                };
                dp2(rd, rn, rm, opcode)
            }
            8 => ldr_str_uoff(rd, 20, rng.pick(32) * 8, true),
            9 => ldr_str_uoff(rd, 20, rng.pick(32) * 8, false),
            10 => diff_logical_imm(rn, rd, rng.pick(3), immr_and, imms_and),
            _ => {
                let opcode = match rng.pick(5) {
                    0 => 0b000010, // UDIV
                    1 => 0b000011, // SDIV
                    2 => 0b001000, // LSLV
                    3 => 0b001001, // LSRV
                    _ => 0b001010, // ASRV
                };
                dp2(rd, rn, rm, opcode)
            }
        };
        insns.push(insn);
    }
    insns.push(wfi());
    insns
}

#[test]
fn randomized_integer_difftest_interpreter_vs_jit() {
    const SEEDS: [u64; 16] = [
        1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987, 1597,
    ];
    for seed in SEEDS {
        let insns = difftest_program(seed);
        let mut interp = cpu_with(&insns, false);
        interp.exec(10_000).expect("interpreter run");
        let mut jit = cpu_with(&insns, true);
        jit.exec(10_000).expect("jit run");
        assert!(
            interp.is_waiting_for_interrupt(),
            "seed {seed} interp pc={:#x}",
            interp.pc()
        );
        assert!(
            jit.is_waiting_for_interrupt(),
            "seed {seed} jit pc={:#x}",
            jit.pc()
        );
        assert!(jit.jit_stats().is_some_and(|(compiled, _, _)| compiled > 0));
        for reg in 0..31 {
            assert_eq!(
                jit.reg(reg),
                interp.reg(reg),
                "seed {seed} x{reg}: jit={:#x} interp={:#x}",
                jit.reg(reg),
                interp.reg(reg)
            );
        }
        assert_eq!(jit.sp(), interp.sp(), "seed {seed} sp");
        assert_eq!(jit.pc(), interp.pc(), "seed {seed} pc");
        assert_eq!(jit.nzcv(), interp.nzcv(), "seed {seed} nzcv");
        for offset in (0..256).step_by(8) {
            let addr = 0x2000 + offset;
            let interp_word = interp.mem_read(addr, 8).expect("interp scratch");
            let jit_word = jit.mem_read(addr, 8).expect("jit scratch");
            assert_eq!(jit_word, interp_word, "seed {seed} mem[{addr:#x}]");
        }
    }
}
