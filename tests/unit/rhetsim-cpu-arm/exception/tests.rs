//! AArch64 EL0/EL1 exception vector, ESR/FAR and ERET tests.

#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::irq::{IrqController, IrqLineDesc, IrqLineId, IrqLineSource, IrqProvider};
use rhetsim_cpu_arm::cpu::ArmCpu;
use rhetsim_cpu_arm::isa::arch::ExceptionLevel;
use rhetsim_cpu_arm::sysreg::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use support::cpu::arm_cpu_with_ram;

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

fn svc(imm: u16) -> u32 {
    0xD400_0001 | (u32::from(imm) << 5)
}

fn eret() -> u32 {
    0xD69F_03E0
}

fn nop() -> u32 {
    0xD503_201F
}

fn image(insns: &[u32]) -> Vec<u8> {
    insns.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn load_at(cpu: &mut ArmCpu, offset: u64, insns: &[u32]) {
    cpu.load_binary(&image(insns), offset);
}

fn cpu() -> ArmCpu {
    let mut cpu = arm_cpu_with_ram("exc", 0x10000, 0);
    cpu.set_jit_enabled(false);
    cpu
}

fn run_until(cpu: &mut ArmCpu, limit: usize, done: impl Fn(&ArmCpu) -> bool) {
    for _ in 0..limit {
        if done(cpu) {
            return;
        }
        cpu.exec(1).unwrap();
    }
    panic!(
        "timeout: pc={:#x} regs={:x?}",
        cpu.pc(),
        (0..15).map(|i| cpu.reg(i)).collect::<Vec<_>>()
    );
}

#[test]
fn svc_from_el1_enters_sync_vector_and_eret_returns() {
    let mut cpu = cpu();
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            svc(0x42),
            movz(14, 0x77, 0),
            0x1400_0000, // B .
        ],
    );
    load_at(
        &mut cpu,
        0x1200, // VBAR + 0x200 (current EL, SPx, sync)
        &[
            mrs(10, SYSREG_ESR_EL1),
            mrs(11, SYSREG_ELR_EL1),
            mrs(12, SYSREG_SPSR_EL1),
            movz(13, 0x55, 0),
            eret(),
        ],
    );
    run_until(&mut cpu, 100, |c| c.reg(14) == 0x77);
    assert_eq!((cpu.reg(10) >> 26) & 0x3F, 0x15, "EC = SVC64");
    assert_eq!(cpu.reg(10) & 0xFFFF, 0x42, "SVC imm16 in ISS");
    assert_ne!(cpu.reg(10) & (1 << 25), 0, "IL bit set");
    assert_eq!(cpu.reg(11), 12, "ELR points after SVC");
    assert_eq!(cpu.reg(12) & 0xF, 5, "EL1h mode in SPSR");
    assert_eq!(cpu.reg(13), 0x55);
    assert_eq!(cpu.el(), ExceptionLevel::El1);
}

#[test]
fn svc_from_el0_enters_lower_el_vector_and_returns_to_el0() {
    let mut cpu = cpu();
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            movz(1, 0x200, 0),
            msr(SYSREG_ELR_EL1, 1),
            movz(2, 0, 0),
            msr(SYSREG_SPSR_EL1, 2),
            eret(),
            0x1400_0000,
        ],
    );
    load_at(&mut cpu, 0x200, &[svc(7), movz(14, 0x99, 0), 0x1400_0000]);
    load_at(
        &mut cpu,
        0x1400, // VBAR + 0x400 (lower EL AArch64, sync)
        &[
            mrs(10, SYSREG_ESR_EL1),
            mrs(11, SYSREG_ELR_EL1),
            mrs(12, SYSREG_SPSR_EL1),
            mrs(13, SYSREG_CURRENTEL),
            movz(15, 0x66, 0),
            eret(),
        ],
    );
    run_until(&mut cpu, 200, |c| c.reg(14) == 0x99);
    assert_eq!((cpu.reg(10) >> 26) & 0x3F, 0x15);
    assert_eq!(cpu.reg(10) & 0xFFFF, 7);
    assert_eq!(cpu.reg(11), 0x204);
    assert_eq!(cpu.reg(12) & 0xF, 0, "EL0t mode in SPSR");
    assert_eq!(cpu.reg(13), 0x4, "CurrentEL = EL1 in handler");
    assert_eq!(cpu.reg(15), 0x66);
    assert_eq!(cpu.el(), ExceptionLevel::El0);
}

#[test]
fn el0_privileged_sysreg_access_traps_to_el1() {
    let mut cpu = cpu();
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            movz(1, 0x200, 0),
            msr(SYSREG_ELR_EL1, 1),
            movz(2, 0, 0),
            msr(SYSREG_SPSR_EL1, 2),
            eret(),
        ],
    );
    load_at(
        &mut cpu,
        0x200,
        &[
            movz(0, 0x999, 0),
            msr(SYSREG_VBAR_EL1, 0),
            movz(14, 1, 0),
            0x1400_0000,
        ],
    );
    load_at(
        &mut cpu,
        0x1400,
        &[
            mrs(10, SYSREG_ESR_EL1),
            mrs(11, SYSREG_ELR_EL1),
            movz(12, 0x55, 0),
            0x1400_0000,
        ],
    );
    run_until(&mut cpu, 200, |c| c.reg(12) == 0x55);
    assert_eq!((cpu.reg(10) >> 26) & 0x3F, 0x18, "trapped MSR/MRS");
    // ISS: op0=3, op1=0, CRn=12, CRm=0, op2=0, Rt=0, direction=write.
    assert_eq!(cpu.reg(10) & 0x01FF_FFFF, 0x0030_3000);
    assert_eq!(cpu.reg(11), 0x204, "ELR points at trapped instruction");
    assert_eq!(cpu.reg(14), 0);
    assert_eq!(cpu.el(), ExceptionLevel::El1);
}

struct NoLineProvider;

impl IrqProvider for NoLineProvider {
    fn irq_lines(&self) -> &[IrqLineDesc] {
        static EMPTY: [IrqLineDesc; 0] = [];
        &EMPTY
    }

    fn line(&self, _hart: u32, _id: &IrqLineId) -> Option<Arc<dyn IrqLineSource>> {
        None
    }
}

struct FakeController {
    pending: Arc<AtomicBool>,
}

impl IrqController for FakeController {
    fn pending_irq(&self, _hart: u32) -> Option<u32> {
        self.pending.load(Ordering::Relaxed).then_some(30)
    }

    fn acknowledge(&self, _hart: u32) -> Option<u32> {
        if self.pending.swap(false, Ordering::Relaxed) {
            Some(30)
        } else {
            None
        }
    }

    fn end_of_interrupt(&self, _hart: u32, _intid: u32) {}
}

#[test]
fn daif_masks_irq_until_daifclr_and_irq_vectors_to_el1_spx() {
    let mut cpu = cpu();
    let pending = Arc::new(AtomicBool::new(false));
    cpu.wire_irq_services(
        0,
        &NoLineProvider,
        Arc::new(FakeController {
            pending: pending.clone(),
        }),
    );
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            0xD503_42DF, // MSR DAIFSet, #2 (mask IRQ)
            movz(5, 0, 0),
            nop(),
            nop(),
            nop(),
            nop(),
            nop(),
            0xD503_42FF, // MSR DAIFClr, #2
            movz(12, 0xBB, 0),
            0x1400_0000,
        ],
    );
    load_at(
        &mut cpu,
        0x1280, // VBAR + 0x280 (current EL, SPx, IRQ)
        &[
            movz(10, 0xAA, 0),
            mrs(13, SYSREG_ICC_IAR1),
            mrs(11, SYSREG_ELR_EL1),
            eret(),
        ],
    );
    // Setup + mask + one instruction with the line asserted while masked.
    cpu.exec(1).unwrap();
    cpu.exec(1).unwrap();
    cpu.exec(1).unwrap();
    pending.store(true, Ordering::Relaxed);
    for _ in 0..6 {
        cpu.exec(1).unwrap();
    }
    assert_eq!(cpu.reg(10), 0, "IRQ must stay masked by DAIF.I");
    assert_eq!(cpu.pc(), 36);
    // DAIFClr executes, then the next dispatch observes the pending line.
    cpu.exec(1).unwrap();
    run_until(&mut cpu, 100, |c| c.reg(12) == 0xBB);
    assert_eq!(cpu.reg(10), 0xAA, "handler ran");
    assert_eq!(cpu.reg(13), 30, "ICC_IAR1 acknowledged the pending IRQ");
    assert_eq!(cpu.reg(11), 40, "ELR points to interrupted instruction");
    assert_eq!(cpu.pc(), 44);
    assert!(!pending.load(Ordering::Relaxed));
    assert_eq!(cpu.el(), ExceptionLevel::El1);
}

#[test]
fn undefined_instruction_sets_esr_and_vectors() {
    let mut cpu = cpu();
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            0xFFFF_FFFF, // undefined instruction
            0x1400_0000,
        ],
    );
    load_at(
        &mut cpu,
        0x1200,
        &[
            mrs(10, SYSREG_ESR_EL1),
            mrs(11, SYSREG_ELR_EL1),
            movz(12, 0x55, 0),
            0x1400_0000,
        ],
    );
    run_until(&mut cpu, 100, |c| c.reg(12) == 0x55);
    assert_eq!((cpu.reg(10) >> 26) & 0x3F, 0x00, "unknown reason EC");
    assert_eq!(cpu.reg(10) & 0x01FF_FFFF, 0, "empty ISS");
    assert_ne!(cpu.reg(10) & (1 << 25), 0, "IL bit set");
    assert_eq!(cpu.reg(11), 8, "ELR points at undefined instruction");
}

#[test]
fn brk_sets_esr_iss_and_vectors() {
    let mut cpu = cpu();
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            0xD420_2460, // BRK #0x123
            0x1400_0000,
        ],
    );
    load_at(
        &mut cpu,
        0x1200,
        &[
            mrs(10, SYSREG_ESR_EL1),
            mrs(11, SYSREG_ELR_EL1),
            movz(12, 0x55, 0),
            0x1400_0000,
        ],
    );
    run_until(&mut cpu, 100, |c| c.reg(12) == 0x55);
    assert_eq!((cpu.reg(10) >> 26) & 0x3F, 0x3C, "EC = BRK");
    assert_eq!(cpu.reg(10) & 0xFFFF, 0x123, "BRK imm16 in ISS");
    assert_eq!(cpu.reg(11), 8, "ELR points at BRK");
}

#[test]
fn el0_fp_simd_traps_until_cpacr_enables_fpen() {
    let mut trapped = cpu();
    load_at(
        &mut trapped,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            movz(1, 0x200, 0),
            msr(SYSREG_ELR_EL1, 1),
            movz(2, 0, 0),
            msr(SYSREG_SPSR_EL1, 2),
            eret(),
        ],
    );
    load_at(&mut trapped, 0x200, &[0x1E61_2802, 0x1400_0000]); // FADD D2,D0,D1
    load_at(
        &mut trapped,
        0x1400,
        &[
            mrs(10, SYSREG_ESR_EL1),
            mrs(11, SYSREG_ELR_EL1),
            mrs(12, SYSREG_SPSR_EL1),
            movz(14, 0x55, 0),
            0x1400_0000,
        ],
    );
    run_until(&mut trapped, 100, |c| c.reg(14) == 0x55);
    assert_eq!((trapped.reg(10) >> 26) & 0x3F, 0x07, "EC = FP/SIMD trap");
    assert_eq!(trapped.reg(11), 0x200, "ELR points at trapped instruction");
    assert_eq!(trapped.reg(12) & 0xF, 0, "trapped from EL0");

    // With CPACR_EL1.FPEN=0b11 the same instruction runs at EL0.
    let mut enabled = cpu();
    load_at(
        &mut enabled,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            movz(3, 0x30, 16), // 0x30 << 16 = 0x300000 (FPEN=11)
            msr(SYSREG_CPACR_EL1, 3),
            movz(1, 0x200, 0),
            msr(SYSREG_ELR_EL1, 1),
            movz(2, 0, 0),
            msr(SYSREG_SPSR_EL1, 2),
            eret(),
        ],
    );
    load_at(
        &mut enabled,
        0x200,
        &[0x1E61_2802, movz(14, 0x77, 0), 0x1400_0000],
    );
    run_until(&mut enabled, 100, |c| c.reg(14) == 0x77);
    assert_eq!(enabled.el(), ExceptionLevel::El0);
}

#[derive(Default)]
struct RecordingSgiController {
    calls: Mutex<Vec<(u32, u64, bool, u32)>>,
}

impl IrqController for RecordingSgiController {
    fn pending_irq(&self, _hart: u32) -> Option<u32> {
        None
    }

    fn acknowledge(&self, _hart: u32) -> Option<u32> {
        None
    }

    fn end_of_interrupt(&self, _hart: u32, _intid: u32) {}

    fn send_private_irq(
        &self,
        source_hart: u32,
        target_affinity: u64,
        broadcast: bool,
        intid: u32,
    ) {
        self.calls
            .lock()
            .unwrap()
            .push((source_hart, target_affinity, broadcast, intid));
    }
}

#[test]
fn icc_sgi1r_decodes_directed_target_lists_affinity_and_broadcast() {
    let controller = Arc::new(RecordingSgiController::default());
    let mut cpu = cpu();
    cpu.wire_irq_services(0, &NoLineProvider, controller.clone());
    load_at(
        &mut cpu,
        0,
        &[
            // Directed SGI 3 to affinity 1 (target-list bit 1).
            movz(0, 2, 0),
            movk(0, 0x0300, 16),
            msr(SYSREG_ICC_SGI1R_EL1, 0),
            // Directed SGI 5 to affinity levels 1 and 0 (targets 1 and 3).
            movz(0, 0xA, 0),
            movk(0, 0x0500, 16),
            msr(SYSREG_ICC_SGI1R_EL1, 0),
            // Directed SGI 9 to affinity 0x202 (affinity1 = 2, target bit 2).
            movz(0, 4, 0),
            movk(0, 0x0902, 16),
            msr(SYSREG_ICC_SGI1R_EL1, 0),
            // Broadcast SGI 5 from CPU0 (IRM bit 40).
            movz(0, 0x500, 16),
            movk(0, 0x100, 32),
            msr(SYSREG_ICC_SGI1R_EL1, 0),
            svc(0),
        ],
    );
    run_until(&mut cpu, 100, |c| c.is_halted() || c.pc() >= 48);
    assert_eq!(
        *controller.calls.lock().unwrap(),
        vec![
            (0, 1, false, 3),
            (0, 1, false, 5),
            (0, 3, false, 5),
            (0, 0x202, false, 9),
            (0, 0, true, 5),
        ]
    );
}

fn wfi() -> u32 {
    0xD503_207F
}

#[test]
fn msr_vbar_zero_svc_vectors_to_address_zero_instead_of_halting() {
    let mut cpu = cpu();
    load_at(&mut cpu, 0, &[svc(0x55)]);
    cpu.exec(1).unwrap();
    assert!(!cpu.is_halted());
    assert_eq!(cpu.pc(), 0x200, "current EL SPx sync vector offset");
    assert_eq!(cpu.sysregs.elr_el1, 4);
    assert_eq!((cpu.sysregs.esr_el1 >> 26) & 0x3F, 0x15);
    assert_ne!(cpu.sysregs.esr_el1 & (1 << 25), 0);
}

#[test]
fn fetch_of_zero_word_raises_undefined_exception_not_halt() {
    let mut cpu = cpu();
    load_at(&mut cpu, 0x200, &[0x1400_0000]); // B . handler
    cpu.exec(1).unwrap();
    assert!(!cpu.is_halted());
    assert_eq!(cpu.pc(), 0x200);
    assert_eq!(cpu.sysregs.elr_el1, 0);
    assert_eq!((cpu.sysregs.esr_el1 >> 26) & 0x3F, 0, "EC = unknown");
    assert_ne!(cpu.sysregs.esr_el1 & (1 << 25), 0, "IL set");
}

#[test]
fn wfi_parks_and_wakes_on_pending_irq() {
    let mut cpu = cpu();
    let pending = Arc::new(AtomicBool::new(false));
    cpu.wire_irq_services(
        0,
        &NoLineProvider,
        Arc::new(FakeController {
            pending: pending.clone(),
        }),
    );
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            wfi(),
            movz(14, 0x33, 0),
            wfi(),
        ],
    );
    load_at(
        &mut cpu,
        0x1280, // VBAR + 0x280 (current EL, SPx, IRQ)
        &[
            mrs(11, SYSREG_ICC_IAR1), // acknowledge clears pending
            eret(),
        ],
    );

    cpu.exec(10).unwrap();
    assert!(cpu.is_waiting_for_interrupt());
    assert_eq!(cpu.pc(), 12, "WFI stops before the next instruction");
    assert_eq!(cpu.reg(14), 0);

    pending.store(true, Ordering::Relaxed);
    assert!(cpu.wake_from_wfi());
    assert!(!cpu.is_waiting_for_interrupt());
    cpu.exec(50).unwrap();
    assert_eq!(cpu.reg(11), 30, "IRQ acknowledged with INTID 30");
    assert_eq!(cpu.reg(14), 0x33);
    assert_eq!(cpu.pc(), 20);
    assert!(cpu.is_waiting_for_interrupt());
}

#[test]
fn wfi_wakes_while_irq_is_masked_and_resumes_as_nop() {
    let mut cpu = cpu();
    let pending = Arc::new(AtomicBool::new(false));
    cpu.wire_irq_services(
        0,
        &NoLineProvider,
        Arc::new(FakeController {
            pending: pending.clone(),
        }),
    );
    load_at(
        &mut cpu,
        0,
        &[
            movz(0, 0x1000, 0),
            msr(SYSREG_VBAR_EL1, 0),
            0xD503_42DF, // DAIFSet #2: mask IRQ
            wfi(),
            movz(14, 0x44, 0),
            wfi(),
        ],
    );
    cpu.exec(10).unwrap();
    assert!(cpu.is_waiting_for_interrupt());
    pending.store(true, Ordering::Relaxed);
    assert!(cpu.wake_from_wfi(), "WFI wake ignores PSTATE.I mask");
    cpu.exec(10).unwrap();
    assert_eq!(
        cpu.reg(14),
        0x44,
        "masked IRQ does not vector; execution resumes"
    );
    assert_eq!(cpu.pc(), 24);
    assert!(cpu.is_waiting_for_interrupt());
    assert!(
        pending.load(Ordering::Relaxed),
        "IRQ still not acknowledged"
    );
}

#[test]
fn resume_from_wfi_clears_waiting_state() {
    let mut cpu = cpu();
    load_at(&mut cpu, 0, &[wfi(), movz(14, 0x55, 0), wfi()]);
    cpu.exec(10).unwrap();
    assert!(cpu.is_waiting_for_interrupt());
    cpu.resume_from_wfi();
    assert!(!cpu.is_waiting_for_interrupt());
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(14), 0x55);
    assert_eq!(cpu.pc(), 12);
    assert!(cpu.is_waiting_for_interrupt());
}
