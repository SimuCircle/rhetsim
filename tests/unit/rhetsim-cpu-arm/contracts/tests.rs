//! Component contract tests: DebugBackend, Unit snapshots and MetricsSource.

#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_cpu_arm::isa::sysreg::{SYSREG_CPACR_EL1, SYSREG_SCTLR_EL1};
use rhetsim_cpu_arm::{
    arm_cpu_class, ArmCpu, ARM_SNAPSHOT_VERSION, DEBUG_REG_F0, DEBUG_REG_PC, DEBUG_REG_SYSREG_BASE,
    DEBUG_REG_VREG_BASE, DEBUG_REG_X0, DEBUG_REG_X31,
};
use rhetsim_kit::backend::execution::{DebugBackend, ExecutionBackend, StepResult};
use rhetsim_kit::error::RhetError;
use rhetsim_kit::metrics::sample;
use rhetsim_kit::unit::{SnapshotStore, UnitCaps, UnitExt};
use support::cpu::arm_cpu_with_ram;

const BASE: u64 = 0x8000_0000;

fn cpu_with(insns: &[u32]) -> ArmCpu {
    let mut cpu = arm_cpu_with_ram("test", 65536, 0);
    let bytes: Vec<u8> = insns.iter().flat_map(|w| w.to_le_bytes()).collect();
    cpu.load_binary(&bytes, 0);
    cpu.set_pc(0);
    cpu
}

fn movz(rd: u32, imm16: u32) -> u32 {
    0xD280_0000 | ((imm16 & 0xFFFF) << 5) | rd
}

#[test]
fn debug_backend_registers_breakpoints_and_single_step() {
    let mut cpu = cpu_with(&[
        movz(1, 42),
        0x9100_0422, // ADD X2, X1, #1
        0xD503_207F, // WFI
    ]);
    assert_eq!(cpu.pc(), 0);
    cpu.write_reg(DEBUG_REG_X0, 99).unwrap();
    assert_eq!(cpu.read_reg(DEBUG_REG_X0).unwrap(), 99);
    cpu.write_reg(1, 0x1234_5678).unwrap();
    assert_eq!(cpu.read_reg(1).unwrap(), 0x1234_5678);
    cpu.write_reg(DEBUG_REG_X31, 0x2000).unwrap();
    assert_eq!(cpu.read_reg(DEBUG_REG_X31).unwrap(), 0x2000);
    cpu.write_reg(DEBUG_REG_F0 + 3, 0x4000_0000_0000_0000)
        .unwrap();
    assert_eq!(
        cpu.read_reg(DEBUG_REG_F0 + 3).unwrap(),
        0x4000_0000_0000_0000
    );
    cpu.write_reg(DEBUG_REG_PC, 0).unwrap();
    assert_eq!(cpu.read_reg(DEBUG_REG_PC).unwrap(), 0);
    cpu.write_reg(DEBUG_REG_SYSREG_BASE + u64::from(SYSREG_SCTLR_EL1), 0x30)
        .unwrap();
    assert_eq!(
        cpu.read_reg(DEBUG_REG_SYSREG_BASE + u64::from(SYSREG_SCTLR_EL1))
            .unwrap(),
        0x30
    );
    cpu.write_reg(
        DEBUG_REG_SYSREG_BASE + u64::from(SYSREG_CPACR_EL1),
        0x300000,
    )
    .unwrap();
    cpu.write_reg(DEBUG_REG_VREG_BASE + 4, 0x1122_3344_5566_7788)
        .unwrap();
    cpu.write_reg(DEBUG_REG_VREG_BASE + 5, 0x99AA_BBCC_DDEE_FF00)
        .unwrap();
    assert_eq!(
        cpu.read_reg(DEBUG_REG_VREG_BASE + 4).unwrap(),
        0x1122_3344_5566_7788
    );
    assert_eq!(
        cpu.read_reg(DEBUG_REG_VREG_BASE + 5).unwrap(),
        0x99AA_BBCC_DDEE_FF00
    );
    assert_eq!(
        cpu.read_reg(DEBUG_REG_F0 + 2).unwrap(),
        0x1122_3344_5566_7788
    );
    assert!(cpu.read_reg(0x3000).is_err());
    assert!(cpu.write_reg(0x3000, 1).is_err());

    cpu.insert_breakpoint(4).unwrap();
    assert_eq!(cpu.single_step().unwrap(), StepResult::Breakpoint(4));
    assert_eq!(cpu.reg(1), 42);
    assert_eq!(DebugBackend::pc(&cpu), 4);

    cpu.remove_breakpoint(4).unwrap();
    assert_eq!(cpu.single_step().unwrap(), StepResult::Ok);
    assert_eq!(cpu.reg(2), 43);
    assert_eq!(DebugBackend::pc(&cpu), 8);
}

#[test]
fn debug_backend_single_step_reports_exceptions() {
    let mut cpu = cpu_with(&[0xFFFF_FFFF]);
    assert_eq!(cpu.single_step().unwrap(), StepResult::Exception(0));
    assert!(!cpu.is_halted());
    assert_eq!(cpu.pc(), 0x200, "sync vector at VBAR + 0x200");
    cpu.halted = true;
    let error = cpu.single_step().expect_err("halted hart cannot step");
    assert!(matches!(error, RhetError::InvalidState(_)), "{error}");
}

#[test]
fn unit_snapshot_round_trips_architectural_state() {
    let mut cpu = cpu_with(&[movz(1, 42), 0xD400_0001]);
    cpu.reg(5);
    cpu.x[5] = 0xDEAD_BEEF_CAFE_BABE;
    cpu.sp_el0 = 0x1000;
    cpu.sp_el1 = 0x2000;
    cpu.pc = BASE + 0x20;
    cpu.pstate.nzcv = 0xA000_0000;
    cpu.pstate.daif = 0x3C0;
    cpu.sysregs.sctlr_el1 = 0x30D0_0000;
    cpu.sysregs.ttbr0_el1 = 0x1234_5000;
    cpu.sysregs.tcr_el1 = 0x2F;
    cpu.sysregs.mair_el1 = 0x44FF;
    cpu.sysregs.cntp_cval_el0 = 0x55;
    cpu.sysregs.cntkctl_el1 = 0x3;
    cpu.fp_simd.v[3] = [0x4009_21FB_5444_2D18, 0x1111_2222_3333_4444];
    cpu.fp_simd.fpcr = 0x0400_0000;
    cpu.fp_simd.fpsr = 0x80;
    cpu.halted = false;
    cpu.wfi = true;
    cpu.wfi_pulse = true;
    cpu.insn_count = 123;
    cpu.exclusive = Some(rhetsim_cpu_arm::isa::arch::ExclusiveAccess {
        addr: BASE + 0x40,
        size: 8,
        value: 0x1122_3344_5566_7788,
    });
    cpu.cur_raw = 0x1234_5678;

    let snapshot = cpu.save_snapshot().expect("save snapshot");
    assert_eq!(snapshot.unit_id.as_str(), "test");
    assert_eq!(snapshot.version, ARM_SNAPSHOT_VERSION);

    let mut restored = arm_cpu_with_ram("test", 65536, 0);
    restored.load_snapshot(&snapshot).expect("load snapshot");
    assert_eq!(restored.x[5], 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(restored.sp_el0, 0x1000);
    assert_eq!(restored.sp_el1, 0x2000);
    assert_eq!(restored.pc, BASE + 0x20);
    assert_eq!(restored.pstate.nzcv, 0xA000_0000);
    assert_eq!(restored.pstate.daif, 0x3C0);
    assert_eq!(restored.sysregs.sctlr_el1, 0x30D0_0000);
    assert_eq!(restored.sysregs.ttbr0_el1, 0x1234_5000);
    assert_eq!(restored.sysregs.tcr_el1, 0x2F);
    assert_eq!(restored.sysregs.mair_el1, 0x44FF);
    assert_eq!(restored.sysregs.cntp_cval_el0, 0x55);
    assert_eq!(restored.sysregs.cntkctl_el1, 0x3);
    assert_eq!(
        restored.fp_simd.v[3],
        [0x4009_21FB_5444_2D18, 0x1111_2222_3333_4444]
    );
    assert_eq!(restored.fp_simd.fpcr, 0x0400_0000);
    assert_eq!(restored.fp_simd.fpsr, 0x80);
    assert!(!restored.halted);
    assert!(restored.wfi);
    assert!(restored.wfi_pulse);
    assert_eq!(restored.insn_count, 123);
    assert_eq!(
        restored.exclusive.map(|e| (e.addr, e.size, e.value)),
        Some((BASE + 0x40, 8, 0x1122_3344_5566_7788))
    );
    assert_eq!(restored.cur_raw, 0x1234_5678);

    // ExecutionBackend state round-trip also preserves FP/SIMD state.
    let state = restored.save_state().expect("save state");
    let mut state_restored = arm_cpu_with_ram("state", 65536, 0);
    state_restored.load_state(&state).expect("load state");
    assert_eq!(
        state_restored.fp_simd.v[3],
        [0x4009_21FB_5444_2D18, 0x1111_2222_3333_4444]
    );
    assert_eq!(state_restored.fp_simd.fpcr, 0x0400_0000);
    assert_eq!(state_restored.fp_simd.fpsr, 0x80);

    let mut wrong_unit = arm_cpu_with_ram("other", 65536, 0);
    let error = wrong_unit
        .load_snapshot(&snapshot)
        .expect_err("unit id mismatch must fail");
    assert!(matches!(error, RhetError::SnapshotError(_)), "{error}");

    let mut wrong_version = snapshot.clone();
    wrong_version.version = ARM_SNAPSHOT_VERSION + 1;
    let error = wrong_unit
        .load_snapshot(&wrong_version)
        .expect_err("version mismatch must fail");
    assert!(matches!(error, RhetError::SnapshotError(_)), "{error}");

    let mut truncated = snapshot.clone();
    truncated.data.pop();
    let error = restored
        .load_snapshot(&truncated)
        .expect_err("truncated data must fail");
    assert!(matches!(error, RhetError::SnapshotError(_)), "{error}");
}

#[test]
fn metrics_source_reports_growing_counters() {
    let mut cpu = cpu_with(&[
        movz(1, 5),
        0x9100_0422, // ADD X2, X1, #1
        0xD503_207F, // WFI
    ]);
    cpu.set_jit_hot_threshold(1);
    let (descs, before) = {
        let source = cpu
            .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
            .expect("metrics source");
        (source.metric_descs().to_vec(), source.sample_metrics())
    };
    assert_eq!(before.len(), descs.len());
    assert_eq!(sample(&before, "instructions"), Some(0));
    for metric in &before {
        assert!(
            descs.iter().any(|desc| desc.name == metric.name),
            "sample {} has no descriptor",
            metric.name
        );
    }
    cpu.exec(100).expect("execute program");
    let source = cpu
        .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
        .expect("metrics source");
    let after = source.sample_metrics();
    assert_eq!(after.len(), descs.len());
    let instructions = sample(&after, "instructions").expect("instructions metric");
    assert!(instructions >= 3, "instructions={instructions}");
    let compiled = sample(&after, "jit_blocks_compiled").expect("jit compile metric");
    let executed = sample(&after, "jit_blocks_executed").expect("jit execute metric");
    assert!(compiled >= 1, "compiled={compiled}");
    assert!(executed >= 1, "executed={executed}");
}

#[test]
fn class_and_unit_declare_debug_and_snapshot_caps() {
    let class = arm_cpu_class().expect("class");
    let required = UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::SNAPSHOTTABLE;
    assert!(class.caps.contains(required), "class caps {:?}", class.caps);
    let cpu = arm_cpu_with_ram("caps", 4096, BASE);
    assert!(UnitCaps::of(&cpu).contains(required));
}

#[test]
fn backend_name_reflects_jit_state() {
    let mut cpu = arm_cpu_with_ram("test", 4096, 0);
    cpu.set_jit_enabled(false);
    assert_eq!(cpu.backend_name(), "aarch64-interp");
    cpu.set_jit_enabled(true);
    assert_eq!(cpu.backend_name(), "aarch64-jit");
}

struct NoMttcgPlatform {
    clock: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl rhetsim_core::backend::mttcg::MttcgPlatform for NoMttcgPlatform {
    fn num_harts(&self) -> usize {
        1
    }

    fn shared_clock(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        std::sync::Arc::clone(&self.clock)
    }

    fn mtime(&self) -> u64 {
        self.clock.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn tick(&self, steps: u64) {
        self.clock
            .fetch_add(steps, std::sync::atomic::Ordering::Relaxed);
    }

    fn set_wake_hook(&self, _hook: Option<rhetsim_core::wake::WakeHook>) {}

    fn set_smp_claim(&self, _enabled: bool) {}

    fn take_uart_output(&self) -> Vec<u8> {
        Vec::new()
    }
}

#[test]
fn arm_cpu_does_not_expose_mttcg_hart_capability() {
    let platform: std::sync::Arc<dyn rhetsim_core::backend::mttcg::MttcgPlatform> =
        std::sync::Arc::new(NoMttcgPlatform {
            clock: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        });
    let cpu = arm_cpu_with_ram("no-mttcg", 4096, BASE);
    let unit: Box<dyn rhetsim_kit::unit::Unit> = Box::new(cpu);
    let converted = unit.into_capability::<rhetsim_core::unit::MttcgHartCapability>((0, platform));
    assert!(
        converted.is_none(),
        "ARM CPU must not expose the unfinished MTTCG hart capability"
    );
}
