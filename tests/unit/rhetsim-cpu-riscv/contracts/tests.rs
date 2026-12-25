//! Component contract tests: DebugBackend, Unit snapshots and MetricsSource.

#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_cpu_riscv::csr;
use rhetsim_cpu_riscv::{
    riscv_cpu_class, RiscvCpu, RiscvCpuType, DEBUG_REG_CSR_BASE, DEBUG_REG_F0, DEBUG_REG_PC,
    DEBUG_REG_VREG_BASE, DEBUG_REG_X0, RISCV_SNAPSHOT_VERSION,
};
use rhetsim_kit::backend::execution::{DebugBackend, ExecutionBackend, StepResult};
use rhetsim_kit::boot::MachineCoreControl;
use rhetsim_kit::error::RhetError;
use rhetsim_kit::metrics::sample;
use rhetsim_kit::unit::{SnapshotStore, UnitCaps, UnitExt};
use support::cpu::{cpu_with_ram, cpu_with_ram_type};

const BASE: u64 = 0x8000_0000;

fn cpu_with(insns: &[u32], cpu_type: RiscvCpuType) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type("test", 4096, BASE, cpu_type);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load instruction");
    }
    cpu
}

#[test]
fn debug_backend_registers_breakpoints_and_single_step() {
    let mut cpu = cpu_with(
        &[
            0x02A0_0093, // addi x1, x0, 42
            0x0010_8113, // addi x2, x1, 1
            0x0000_0073, // ecall
        ],
        RiscvCpuType::Virt,
    );

    assert_eq!(cpu.pc(), BASE);
    cpu.write_reg(DEBUG_REG_X0, 99).unwrap();
    assert_eq!(cpu.read_reg(DEBUG_REG_X0).unwrap(), 0);
    cpu.write_reg(1, 0x1234_5678).unwrap();
    assert_eq!(cpu.read_reg(1).unwrap(), 0x1234_5678);
    cpu.write_reg(DEBUG_REG_F0 + 3, 0x4000_0000_0000_0000)
        .unwrap();
    assert_eq!(
        cpu.read_reg(DEBUG_REG_F0 + 3).unwrap(),
        0x4000_0000_0000_0000
    );
    cpu.write_reg(DEBUG_REG_PC, BASE).unwrap();
    assert_eq!(cpu.read_reg(DEBUG_REG_PC).unwrap(), BASE);
    cpu.write_reg(DEBUG_REG_CSR_BASE + csr::MSCRATCH as u64, 0x55)
        .unwrap();
    assert_eq!(
        cpu.read_reg(DEBUG_REG_CSR_BASE + csr::MSCRATCH as u64)
            .unwrap(),
        0x55
    );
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
    assert!(cpu.write_reg(0x3000, 1).is_err());
    assert!(cpu.read_reg(0x3000).is_err());

    cpu.insert_breakpoint(BASE + 4).unwrap();
    assert_eq!(cpu.single_step().unwrap(), StepResult::Breakpoint(BASE + 4));
    assert_eq!(cpu.reg(1), 42);
    assert_eq!(cpu.pc(), BASE + 4);
    assert_eq!(cpu.pc(), DebugBackend::pc(&cpu));

    cpu.remove_breakpoint(BASE + 4).unwrap();
    assert_eq!(cpu.single_step().unwrap(), StepResult::Ok);
    assert_eq!(cpu.reg(2), 43);
    assert_eq!(cpu.pc(), BASE + 8);
}

#[test]
fn debug_backend_single_step_reports_exceptions() {
    let mut cpu = cpu_with(&[0x0000_0000], RiscvCpuType::RhetSimRv64Ima);
    assert_eq!(cpu.single_step().unwrap(), StepResult::Exception(2));
    assert!(cpu.is_halted());
    let error = cpu.single_step().expect_err("halted hart cannot step");
    assert!(matches!(error, RhetError::InvalidState(_)), "{error}");
}

#[test]
fn unit_snapshot_round_trips_architectural_state() {
    let mut cpu = cpu_with(
        &[
            0x02A0_0093, // addi x1, x0, 42
            0x0000_0073, // ecall
        ],
        RiscvCpuType::Virt,
    );
    cpu.regs[5] = 0xDEAD_BEEF_CAFE_BABE;
    cpu.fregs[3] = 0x4009_21FB_5444_2D18;
    cpu.vregs[2] = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888];
    cpu.pc = BASE + 0x20;
    cpu.halted = false;
    cpu.priv_mode = csr::PRV_S;
    cpu.insn_size = 2;
    cpu.insn_count = 123;
    cpu.idle_time = 7;
    cpu.reservation = Some(rhetsim_cpu_riscv::isa::arch::Reservation {
        pa: BASE + 0x40,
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
    cpu.csr_mut().satp = 8 << 60 | 0x12345;
    cpu.csr_mut().fcsr = 0x80;
    cpu.csr_mut().pmpaddr[0] = 0x2000;
    cpu.csr_mut().vstart = 1;
    cpu.csr_mut().vl = 2;
    cpu.csr_mut().vtype = 3;
    cpu.csr_mut().vcsr = 7;

    let snapshot = cpu.save_snapshot().expect("save snapshot");
    assert_eq!(snapshot.unit_id.as_str(), "test");
    assert_eq!(snapshot.version, RISCV_SNAPSHOT_VERSION);

    let mut restored = cpu_with_ram_type("test", 4096, BASE, RiscvCpuType::Virt);
    restored.regs[5] = 0;
    restored.load_snapshot(&snapshot).expect("load snapshot");

    assert_eq!(restored.regs[5], 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(restored.regs[0], 0);
    assert_eq!(restored.fregs[3], 0x4009_21FB_5444_2D18);
    assert_eq!(
        restored.vregs[2],
        [0x1111_2222_3333_4444, 0x5555_6666_7777_8888]
    );
    assert_eq!(restored.pc, BASE + 0x20);
    assert!(!restored.halted);
    assert_eq!(restored.priv_mode, csr::PRV_S);
    assert_eq!(restored.insn_size, 2);
    assert_eq!(restored.insn_count, 123);
    assert_eq!(restored.idle_time, 7);
    assert_eq!(
        restored.reservation,
        Some(rhetsim_cpu_riscv::isa::arch::Reservation {
            pa: BASE + 0x40,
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
    assert_eq!(restored.csr.satp, 8 << 60 | 0x12345);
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

    let mut wrong_unit = cpu_with_ram_type("other", 4096, BASE, RiscvCpuType::Virt);
    let error = wrong_unit
        .load_snapshot(&snapshot)
        .expect_err("unit id mismatch must fail");
    assert!(matches!(error, RhetError::SnapshotError(_)), "{error}");

    let mut wrong_version = snapshot.clone();
    wrong_version.version = RISCV_SNAPSHOT_VERSION + 1;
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

    let mut other_profile = cpu_with_ram_type("test", 4096, BASE, RiscvCpuType::U74);
    let error = other_profile
        .load_snapshot(&snapshot)
        .expect_err("profile mismatch must fail");
    assert!(matches!(error, RhetError::SnapshotError(_)), "{error}");
}

#[test]
fn metrics_source_reports_growing_counters() {
    let mut cpu = cpu_with(
        &[
            0x0050_0093, // addi x1, x0, 5
            0x0010_8113, // addi x2, x1, 1
            0x0000_0073, // ecall
        ],
        RiscvCpuType::Virt,
    );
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
    let before_instructions = sample(&before, "instructions").expect("instructions metric");
    assert!(
        instructions > before_instructions,
        "{before_instructions} -> {instructions}"
    );
    assert!(instructions >= 3, "instructions={instructions}");
    let compiled = sample(&after, "jit_blocks_compiled").expect("jit compile metric");
    let executed = sample(&after, "jit_blocks_executed").expect("jit execute metric");
    assert!(compiled >= 1, "compiled={compiled}");
    assert!(executed >= 1, "executed={executed}");
}

#[test]
fn class_and_unit_declare_debug_and_snapshot_caps() {
    let class = riscv_cpu_class().expect("class");
    let required = UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::SNAPSHOTTABLE;
    assert!(class.caps.contains(required), "class caps {:?}", class.caps);
    let cpu = cpu_with_ram("caps", 4096, BASE);
    assert!(UnitCaps::of(&cpu).contains(required));
}

#[test]
fn backend_name_reflects_profile_and_jit() {
    let mut virt = cpu_with_ram_type("test", 4096, BASE, RiscvCpuType::Virt);
    assert_eq!(virt.backend_name(), "rv64-virt-jit");
    virt.set_jit_enabled(false);
    assert_eq!(virt.backend_name(), "rv64-virt-interp");

    let mut c908v = cpu_with_ram_type("test", 4096, BASE, RiscvCpuType::C908V);
    assert_eq!(c908v.backend_name(), "rv64-c908v-jit");
    c908v.set_jit_enabled(false);
    assert_eq!(c908v.backend_name(), "rv64-c908v-interp");

    let u74 = cpu_with_ram_type("test", 4096, BASE, RiscvCpuType::U74);
    assert_eq!(u74.backend_name(), "rv64-u74-jit");
}

#[test]
fn reset_clears_fp_registers() {
    let mut cpu = support::cpu::cpu_with_ram("reset-fp", 4096, 0);
    cpu.set_fp64(1, 2.0);
    cpu.set_fp32(2, 3.0);
    assert_ne!(cpu.freg(1), 0);
    assert_ne!(cpu.freg(2), 0);
    rhetsim_kit::backend::execution::ExecutionBackend::reset(&mut cpu).expect("reset");
    assert_eq!(cpu.freg(1), 0);
    assert_eq!(cpu.freg(2), 0);
}
