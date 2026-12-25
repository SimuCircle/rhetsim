//! Integration test: ARM CPU + GICv3 interrupt-driven program
//!
//! Demonstrates the full IRQ flow:
//!   1. ARM CPU sets VBAR_EL1 and enables GIC via ICC system registers
//!   2. CPU enters poll loop waiting for a flag
//!   3. Test harness raises SPI 32 on the GIC
//!   4. CPU takes IRQ exception, vectors to VBAR+0x280 (current EL, SPx)
//!   5. Handler acknowledges (ICC_IAR1), sets flag, EOIs (ICC_EOIR1), ERETurns
//!   6. CPU resumes, sees flag set, executes WFI

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::security::SecurityWorld;
use rhetsim_cpu_arm::cpu::ArmCpu;
use rhetsim_intc_gicv3::Gicv3;
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

const DRAM_BASE: u64 = 0x4000_0000;
const DRAM_SIZE: usize = 0x1_0000; // 64 KiB
const GIC_BASE: u64 = 0x0800_0000;

#[test]
fn arm_gicv3_spi_interrupt() {
    let dram = Arc::new(Dram::with_base("dram0", DRAM_SIZE, DRAM_BASE));
    let gic = Arc::new(Gicv3::new("gic0", 1, 64, GIC_BASE));

    let mut bus = MemBus::new("sys-bus");
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        DRAM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        gic.clone() as Arc<dyn MemTarget>,
        GIC_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    let mut cpu = ArmCpu::with_bus("arm0", bus.clone(), DRAM_BASE);
    cpu.wire_irq_services(0, &*gic, gic.clone());
    cpu.set_sp(DRAM_BASE + DRAM_SIZE as u64);

    // ── Main code at DRAM_BASE ────────────────────────────────────
    //   MOVZ X0, #0x2000
    //   MOVK X0, #0x4000, lsl #16   -> X0 = VBAR = 0x4000_2000
    //   MSR  VBAR_EL1, X0
    //   MOVZ X0, #1
    //   MSR  ICC_IGRPEN1_EL1, X0    -> enable Group 1
    //   MOVZ X0, #0xFF
    //   MSR  ICC_PMR_EL1, X0        -> PMR = 0xFF (allow all priorities)
    //   MOVZ X1, #0x100
    //   MOVK X1, #0x4000, lsl #16   -> X1 = flag addr = 0x4000_0100
    //   STR  XZR, [X1]              -> flag = 0
    // poll:
    //   LDR  X2, [X1]
    //   CBZ  X2, poll
    //   WFI
    let main_code: Vec<u32> = vec![
        0xD2840000, // MOVZ X0, #0x2000
        0xF2A80000, // MOVK X0, #0x4000, lsl #16
        0xD518C000, // MSR VBAR_EL1, X0
        0xD2800020, // MOVZ X0, #1
        0xD518CCE0, // MSR ICC_IGRPEN1_EL1, X0
        0xD2801FE0, // MOVZ X0, #0xFF
        0xD5184600, // MSR ICC_PMR_EL1, X0
        0xD2802001, // MOVZ X1, #0x100
        0xF2A80001, // MOVK X1, #0x4000, lsl #16
        0xF900003F, // STR XZR, [X1]
        0xF9400022, // LDR X2, [X1]        (poll)
        0xB4FFFFE2, // CBZ X2, -4          (back to LDR)
        0xD503207F, // WFI
    ];
    let main_bytes: Vec<u8> = main_code.iter().flat_map(|w| w.to_le_bytes()).collect();
    for (i, &b) in main_bytes.iter().enumerate() {
        bus.write(
            DRAM_BASE + i as u64,
            MemAccessSize::U8,
            b as u64,
            0,
            SecurityWorld::Root,
        )
        .unwrap();
    }

    // ── IRQ handler at VBAR + 0x280 = DRAM_BASE + 0x2280 ─────────
    //   MRS  X10, ICC_IAR1_EL1       -> acknowledge, X10 = INTID
    //   MOVZ X11, #0x100
    //   MOVK X11, #0x4000, lsl #16   -> X11 = flag addr
    //   MOVZ X12, #1
    //   STR  X12, [X11]              -> flag = 1
    //   MSR  ICC_EOIR1_EL1, X10      -> end-of-interrupt
    //   ERET
    let handler_code: Vec<u32> = vec![
        0xD538CC0A, // MRS X10, ICC_IAR1_EL1
        0xD280200B, // MOVZ X11, #0x100
        0xF2A8000B, // MOVK X11, #0x4000, lsl #16
        0xD280002C, // MOVZ X12, #1
        0xF900016C, // STR X12, [X11]
        0xD518CC2A, // MSR ICC_EOIR1_EL1, X10
        0xD69F03E0, // ERET
    ];
    let handler_bytes: Vec<u8> = handler_code.iter().flat_map(|w| w.to_le_bytes()).collect();
    let handler_offset = 0x2280u64;
    for (i, &b) in handler_bytes.iter().enumerate() {
        bus.write(
            DRAM_BASE + handler_offset + i as u64,
            MemAccessSize::U8,
            b as u64,
            0,
            SecurityWorld::Root,
        )
        .unwrap();
    }

    // ── Configure GIC: enable SPI 32, priority 0x40, routed to CPU 0 ──
    gic.configure_spi(32, 0x40, 0);

    // Phase 1: run setup + enter poll loop
    cpu.exec(15).unwrap();
    assert!(!cpu.is_halted(), "CPU should be polling, not halted");
    assert!(
        !cpu.is_waiting_for_interrupt(),
        "poll loop has not reached WFI"
    );

    // Phase 2: send a single SPI 32 pulse (the handler does not deassert a
    // level line, so keep this one-shot flow edge-latched).
    gic.pulse(32).unwrap();
    assert!(gic.pending_irq(0).is_some(), "SPI 32 should be pending");

    // Phase 3: handler fires, sets flag, ERET, main sees flag and parks in WFI
    cpu.exec(30).unwrap();

    assert!(cpu.is_waiting_for_interrupt(), "CPU should park at WFI");
    assert!(!cpu.is_halted());
    assert_eq!(cpu.reg(10), 32, "X10 should hold acknowledged INTID = 32");
    assert_eq!(cpu.reg(12), 1, "X12 = flag value = 1");
}

fn movz(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xD280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn movk(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xF280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn mrs(rt: u32, sysreg: u16) -> u32 {
    0xD520_0000 | (u32::from(sysreg) << 5) | rt
}

fn msr(sysreg: u16, rt: u32) -> u32 {
    0xD500_0000 | (u32::from(sysreg) << 5) | rt
}

struct TestTimer(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl rhetsim_core::irq::TimerSource for TestTimer {
    fn time_ticks(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[test]
fn arm_gicv3_generic_timer_ppi_interrupt() {
    use rhetsim_cpu_arm::sysreg::{SYSREG_CNTP_CTL_EL0, SYSREG_CNTP_CVAL_EL0, SYSREG_VBAR_EL1};

    let dram = Arc::new(Dram::with_base("dram0", DRAM_SIZE, DRAM_BASE));
    let gic = Arc::new(Gicv3::new("gic0", 1, 64, GIC_BASE));
    gic.gicd.write().unwrap().set_control(0x2); // EnableGrp1NS
    gic.gicrs[0].set_group(1 << 30);
    gic.gicrs[0].set_enable(30, true); // EL1 physical timer PPI
    gic.gicrs[0].set_priority(30, 0x40);

    let mut bus = MemBus::new("sys-bus");
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        DRAM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        gic.clone() as Arc<dyn MemTarget>,
        GIC_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut cpu = ArmCpu::with_bus("arm0", bus.clone(), DRAM_BASE);
    cpu.wire_irq_services(0, &*gic, gic.clone());
    cpu.wire_timer_source(Arc::new(TestTimer(ticks.clone())));
    cpu.set_sp(DRAM_BASE + DRAM_SIZE as u64);
    cpu.set_jit_enabled(false);

    let main_code = vec![
        movz(0, 0x2000, 0),
        movk(0, 0x4000, 16),
        msr(SYSREG_VBAR_EL1, 0),
        movz(0, 1, 0),
        0xD518_CCE0, // MSR ICC_IGRPEN1_EL1, X0
        movz(0, 0xFF, 0),
        0xD518_4600, // MSR ICC_PMR_EL1, X0
        movz(1, 100, 0),
        msr(SYSREG_CNTP_CVAL_EL0, 1),
        movz(2, 1, 0),
        msr(SYSREG_CNTP_CTL_EL0, 2),
        movz(3, 0x100, 0),
        movk(3, 0x4000, 16),
        0xF900_007F, // STR XZR, [X3]
        0xF940_0064, // LDR X4, [X3] (poll)
        0xB4FF_FFE4, // CBZ X4, poll
        0xD400_0001, // SVC #0
    ];
    let main_bytes: Vec<u8> = main_code.iter().flat_map(|w| w.to_le_bytes()).collect();
    for (i, &b) in main_bytes.iter().enumerate() {
        bus.write(
            DRAM_BASE + i as u64,
            MemAccessSize::U8,
            b as u64,
            0,
            SecurityWorld::Root,
        )
        .unwrap();
    }

    let handler_code = [
        mrs(10, 0xC660), // ICC_IAR1_EL1
        movz(11, 0x100, 0),
        movk(11, 0x4000, 16),
        movz(12, 1, 0),
        0xF900_016C,                  // STR X12, [X11]
        msr(SYSREG_CNTP_CTL_EL0, 31), // disable timer (XZR)
        0xD518_CC2A,                  // MSR ICC_EOIR1_EL1, X10
        0xD69F_03E0,                  // ERET
    ];
    let handler_bytes: Vec<u8> = handler_code.iter().flat_map(|w| w.to_le_bytes()).collect();
    for (i, &b) in handler_bytes.iter().enumerate() {
        bus.write(
            DRAM_BASE + 0x2280 + i as u64,
            MemAccessSize::U8,
            b as u64,
            0,
            SecurityWorld::Root,
        )
        .unwrap();
    }

    // Reach the polling loop with the timer not yet expired.
    cpu.exec(30).unwrap();
    assert_eq!(cpu.read_memory(DRAM_BASE + 0x100, 8), 0);
    assert_eq!(cpu.reg(10), 0);

    // Advance the wired timer past CVAL -> PPI 30 becomes pending and vectors.
    ticks.store(100, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..80 {
        cpu.exec(1).unwrap();
        if cpu.reg(12) == 1 && cpu.read_memory(DRAM_BASE + 0x100, 8) == 1 {
            break;
        }
    }
    assert_eq!(cpu.reg(10), 30, "acknowledged timer PPI");
    assert_eq!(cpu.reg(12), 1);
    assert_eq!(cpu.read_memory(DRAM_BASE + 0x100, 8), 1);
    // Let the handler disable the timer, EOI and ERET back to the poll loop.
    for _ in 0..20 {
        cpu.exec(1).unwrap();
    }
    // EOI cleared active; the timer is disabled so no further IRQ is pending.
    assert!(gic.pending_irq(0).is_none());
}
